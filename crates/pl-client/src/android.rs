//! Android (M10, 20/11/2026): the app's texture for each remote screen, handed over by Kotlin (`Core.kt`).
//! The hardware decoder of that screen (`mediacodec`) draws straight into it.

use std::ffi::{CString, c_char, c_int, c_void};
use std::io::{BufRead as _, BufReader};
use std::os::fd::FromRawFd as _;

use jni_sys::{JNI_VERSION_1_6, JNIEnv, JavaVM, jclass, jint, jlong, jobject};
use ndk::native_window::NativeWindow;

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// Kotlin loads the core (`System.loadLibrary`) when the app starts: from then on, what the core writes to
/// stderr (`eprintln!`, the same lines as on Linux) goes to the Android log, tag "portlight". Android drops
/// stderr otherwise.
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(_vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
    stderr_to_log();
    JNI_VERSION_1_6
}

fn stderr_to_log() {
    let mut fds = [0 as c_int; 2];
    // SAFETY: `fds` has room for the two ends; fd 2 is replaced by the pipe's write end.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 || unsafe { libc::dup2(fds[1], 2) } < 0 {
        return;
    }
    // SAFETY: the read end is ours alone from here on.
    let reader = BufReader::new(unsafe { std::fs::File::from_raw_fd(fds[0]) });
    let _ = std::thread::Builder::new().name("pl-log".to_owned()).spawn(move || {
        let tag = c"portlight";
        for line in reader.split(b'\n').map_while(Result::ok) {
            if let Ok(text) = CString::new(line) {
                // SAFETY: both strings end with NUL; 4 = ANDROID_LOG_INFO.
                unsafe { __android_log_write(4, tag.as_ptr(), text.as_ptr()) };
            }
        }
    });
}

/// The app's context, once, at the start: the sound (cpal, through AAudio) asks Android for it.
///
/// # Safety
/// Called by Java only: `env` is the calling thread's environment, `context` the application's context.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_store_themechanic_portlight_Core_init(env: *mut JNIEnv, _class: jclass, context: jobject) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        // SAFETY: as the function's contract says; the context is kept as a global reference for good.
        unsafe {
            let functions = &**env;
            let mut vm: *mut JavaVM = std::ptr::null_mut();
            let (Some(get_vm), Some(new_global)) = (functions.GetJavaVM, functions.NewGlobalRef) else { return };
            if get_vm(env, &mut vm) != 0 || vm.is_null() {
                return;
            }
            let global = new_global(env, context);
            ndk_context::initialize_android_context(vm.cast(), global.cast());
        }
    });
}

/// The texture of `surface` in `session` is the Android `Surface` `target` now. 1 when it could be used.
///
/// # Safety
/// Called by Java only: `env` is the calling thread's environment, `target` an android.view.Surface or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_store_themechanic_portlight_Core_attach(env: *mut JNIEnv, _class: jclass,
                                                                           session: jlong, surface: jint,
                                                                           target: jobject) -> jint {
    let Some(screen) = crate::session(session as u64).and_then(|s| s.shared().screens.get(surface as u16)) else {
        return 0;
    };
    // SAFETY: as the function's contract says.
    let window = if target.is_null() { None } else { unsafe { NativeWindow::from_surface(env, target) } };
    let ok = window.is_some();
    screen.set_window(window);
    jint::from(ok)
}

/// The texture of `surface` in `session` is gone (the app went to the background, or the screen closed).
#[unsafe(no_mangle)]
pub extern "system" fn Java_store_themechanic_portlight_Core_detach(_env: *mut JNIEnv, _class: jclass, session: jlong,
                                                                    surface: jint) {
    if let Some(screen) = crate::session(session as u64).and_then(|s| s.shared().screens.get(surface as u16)) {
        screen.set_window(None);
    }
}
