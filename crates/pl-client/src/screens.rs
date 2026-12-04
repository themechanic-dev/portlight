//! The remote computer's screens as the app shows them: where each one sits on the remote desktop, and its
//! newest picture as the decoder gives it (YUV 4:2:0), for the graphics card to turn into colour.
//!
//! Each screen keeps three pictures, so that the decoder and the app never wait on each other: the one the
//! app shows (`shown`), the newest one not yet taken (`latest`), and a spare the decoder fills next. A
//! decoder that is faster than the app replaces `latest`; the app always takes the newest.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// A decoded picture, 4:2:0: a full-size Y plane and half-size U and V planes.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub y_stride: usize,
    pub uv_stride: usize,
}

impl Picture {
    /// Copy planes in, cropped to `width` × `height` (the decoder's planes may be taller: H.264 works in
    /// blocks of 16, so 1080 rows are decoded as 1088). Reuses this picture's memory.
    #[allow(clippy::too_many_arguments)]
    pub fn fill(&mut self, width: u32, height: u32, y: &[u8], u: &[u8], v: &[u8], y_stride: usize,
                uv_stride: usize) {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        self.width = width;
        self.height = height;
        self.y_stride = w;
        self.uv_stride = cw;
        copy_plane(&mut self.y, y, y_stride, w, h);
        copy_plane(&mut self.u, u, uv_stride, cw, ch);
        copy_plane(&mut self.v, v, uv_stride, cw, ch);
    }
}

fn copy_plane(dst: &mut Vec<u8>, src: &[u8], stride: usize, w: usize, h: usize) {
    dst.clear();
    dst.reserve(w * h);
    for row in 0..h {
        let start = row * stride;
        dst.extend_from_slice(&src[start..start + w]);
    }
}

/// Where a screen (an EGFX surface) sits on the remote desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub surface: u16,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Mapped to the desktop: a surface only shows once the server has placed it.
    pub mapped: bool,
}

#[derive(Default)]
struct Slots {
    latest: Option<Picture>,
    latest_seq: u64,
    spare: Option<Picture>,
}

/// One screen: its place and its pictures.
pub struct Screen {
    place: Mutex<Place>,
    slots: Mutex<Slots>,
    shown: Mutex<(Option<Picture>, u64)>,
    /// Android: where the hardware decoder draws this screen (the app's texture), and a number that changes
    /// whenever that does.
    #[cfg(target_os = "android")]
    window: Mutex<(u64, Option<ndk::native_window::NativeWindow>)>,
}

impl Screen {
    pub fn new(place: Place) -> Self {
        Self {
            place: Mutex::new(place),
            slots: Mutex::new(Slots::default()),
            shown: Mutex::new((None, 0)),
            #[cfg(target_os = "android")]
            window: Mutex::new((0, None)),
        }
    }

    /// Android: the app's texture for this screen came (or went, `None`).
    #[cfg(target_os = "android")]
    pub fn set_window(&self, window: Option<ndk::native_window::NativeWindow>) {
        let mut w = self.window.lock().unwrap();
        w.0 += 1;
        w.1 = window;
    }

    /// Android: the texture to draw into now, and its number.
    #[cfg(target_os = "android")]
    pub fn window(&self) -> (u64, Option<ndk::native_window::NativeWindow>) {
        let w = self.window.lock().unwrap();
        (w.0, w.1.clone())
    }

    pub fn place(&self) -> Place {
        *self.place.lock().unwrap()
    }

    pub fn set_place(&self, f: impl FnOnce(&mut Place)) {
        f(&mut self.place.lock().unwrap());
    }

    /// For the decoder: a picture to fill (the spare, or a new one).
    pub fn take_spare(&self) -> Picture {
        self.slots.lock().unwrap().spare.take().unwrap_or_default()
    }

    /// For the decoder: the picture it filled becomes the newest. Returns its number.
    pub fn publish(&self, picture: Picture) -> u64 {
        let mut s = self.slots.lock().unwrap();
        let old = s.latest.replace(picture);
        if s.spare.is_none() {
            s.spare = old;
        }
        s.latest_seq += 1;
        s.latest_seq
    }

    /// For the app: take the newest picture to show, if there is a newer one than shown, and look at the
    /// shown one. `f` gets the picture and whether it is new; nothing when there has never been one.
    pub fn with_shown<R>(&self, f: impl FnOnce(&Picture, u64, bool) -> R) -> Option<R> {
        let mut shown = self.shown.lock().unwrap();
        let fresh = {
            let mut s = self.slots.lock().unwrap();
            if s.latest_seq > shown.1 && s.latest.is_some() {
                let new = s.latest.take();
                let old = std::mem::replace(&mut shown.0, new);
                if s.spare.is_none() {
                    s.spare = old;
                }
                shown.1 = s.latest_seq;
                true
            } else {
                false
            }
        };
        let seq = shown.1;
        shown.0.as_ref().map(|p| f(p, seq, fresh))
    }

    /// Look at the newest picture without taking it (a screenshot for Claude, from any thread). Both locks
    /// are held while `f` runs, in the order `with_shown` takes them: the picture the app may be reading is
    /// never replaced meanwhile, and the decoder waits.
    pub fn with_newest<R>(&self, f: impl FnOnce(&Picture) -> R) -> Option<R> {
        let shown = self.shown.lock().unwrap();
        let slots = self.slots.lock().unwrap();
        match (&slots.latest, &shown.0) {
            (Some(latest), _) if slots.latest_seq > shown.1 => Some(f(latest)),
            (_, Some(p)) => Some(f(p)),
            (Some(latest), None) => Some(f(latest)),
            (None, None) => None,
        }
    }

    /// Raw access for the C ABI: the shown picture, refreshed. The planes stay valid until the next call
    /// for this screen (only the app's one thread calls it) or until the session is closed.
    pub fn acquire_raw(&self) -> Option<(*const Picture, u64, bool)> {
        self.with_shown(|p, seq, fresh| (p as *const Picture, seq, fresh))
    }
}

/// All screens of a session, by surface id.
#[derive(Default)]
pub struct Screens {
    by_surface: Mutex<BTreeMap<u16, Arc<Screen>>>,
}

impl Screens {
    pub fn get(&self, surface: u16) -> Option<Arc<Screen>> {
        self.by_surface.lock().unwrap().get(&surface).cloned()
    }

    pub fn get_or_add(&self, place: Place) -> Arc<Screen> {
        self.by_surface.lock().unwrap().entry(place.surface).or_insert_with(|| Arc::new(Screen::new(place))).clone()
    }

    pub fn remove(&self, surface: u16) -> Option<Arc<Screen>> {
        self.by_surface.lock().unwrap().remove(&surface)
    }

    pub fn clear(&self) {
        self.by_surface.lock().unwrap().clear();
    }

    /// Every screen's place, mapped ones only, by surface id.
    pub fn places(&self) -> Vec<Place> {
        self.by_surface.lock().unwrap().values().map(|s| s.place()).filter(|p| p.mapped).collect()
    }

    /// The bounding box of the mapped screens: the remote desktop's size.
    pub fn desktop_size(&self) -> (u32, u32) {
        self.places().iter().fold((0, 0), |(w, h), p| (w.max(p.x + p.width), h.max(p.y + p.height)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic(n: u8) -> Picture {
        Picture { width: 2, height: 2, y: vec![n; 4], u: vec![n], v: vec![n], y_stride: 2, uv_stride: 1 }
    }

    fn place(surface: u16, x: u32, w: u32) -> Place {
        Place { surface, x, y: 0, width: w, height: 1080, mapped: true }
    }

    #[test]
    fn the_app_always_gets_the_newest_picture() {
        let s = Screen::new(place(1, 0, 2));
        assert!(s.with_shown(|_, _, _| ()).is_none(), "nothing before the first picture");
        s.publish(pic(1));
        s.publish(pic(2)); // the decoder was faster than the app: 1 is never shown
        assert_eq!(s.with_shown(|p, seq, fresh| (p.y[0], seq, fresh)), Some((2, 2, true)));
        assert_eq!(s.with_shown(|p, seq, fresh| (p.y[0], seq, fresh)), Some((2, 2, false)), "same one again");
        s.publish(pic(3));
        assert_eq!(s.with_shown(|p, _, fresh| (p.y[0], fresh)), Some((3, true)));
    }

    #[test]
    fn a_look_at_the_newest_takes_nothing_from_the_app() {
        let s = Screen::new(place(1, 0, 2));
        assert!(s.with_newest(|_| ()).is_none());
        s.publish(pic(1));
        assert_eq!(s.with_newest(|p| p.y[0]), Some(1));
        assert_eq!(s.with_shown(|p, _, fresh| (p.y[0], fresh)), Some((1, true)), "still new for the app");
        s.publish(pic(2));
        assert_eq!(s.with_newest(|p| p.y[0]), Some(2));
        assert_eq!(s.with_shown(|p, _, _| p.y[0]), Some(2));
        assert_eq!(s.with_newest(|p| p.y[0]), Some(2), "the shown one, once taken");
    }

    #[test]
    fn three_pictures_go_round_without_new_memory() {
        let s = Screen::new(place(1, 0, 2));
        for n in 0..10u8 {
            let mut p = s.take_spare();
            if n >= 3 {
                assert!(p.y.capacity() >= 4, "round {n}: a used picture comes back as the spare");
            }
            p.fill(2, 2, &[n; 4], &[n], &[n], 2, 1);
            s.publish(p);
            s.with_shown(|p, _, _| assert_eq!(p.y[0], n));
        }
    }

    #[test]
    fn fill_crops_the_decoders_taller_planes() {
        // A 3×3 picture decoded as 4×4 with strides 8 and 4.
        let y: Vec<u8> = (0..32).collect();
        let uv: Vec<u8> = (0..8).collect();
        let mut p = Picture::default();
        p.fill(3, 3, &y, &uv, &uv, 8, 4);
        assert_eq!(p.y, vec![0, 1, 2, 8, 9, 10, 16, 17, 18]);
        assert_eq!(p.u, vec![0, 1, 4, 5]); // 2×2 for 3×3
        assert_eq!((p.y_stride, p.uv_stride), (3, 2));
    }

    #[test]
    fn the_desktop_spans_the_mapped_screens() {
        let all = Screens::default();
        all.get_or_add(place(1, 0, 1920));
        all.get_or_add(place(2, 1920, 3840));
        all.get_or_add(Place { mapped: false, ..place(3, 9000, 1920) });
        assert_eq!(all.desktop_size(), (5760, 1080));
        assert_eq!(all.places().len(), 2);
    }
}
