#!/usr/bin/env python3
"""TESTS ONLY: check a recorded test tone (440 Hz) for gaps.

    python3 -I tools/tone-check.py RECORDING [RECORDING ...]

A recording is a WAV file (16-bit or float, any channels; the left one is used) or raw float32 mono at 48 kHz
(the WASAPI loopback recorder's loop.raw). It prints the tone's frequency over the whole sound, from its rising
zero crossings, and every run of at least 0.5 ms of near-silence inside the sound. A gap that is played adds
time, so the frequency drops below 440.00 Hz even when the gap is too short for a 10 ms level check to see it
(20/11/2026: 8 ms of silence about once a second came out as 437.6 Hz).
"""
import array, math, sys
for path in sys.argv[1:]:
    raw = open(path, 'rb').read(); sr, ch, fmt, bits = 48000, 1, 3, 32
    if raw[:4] == b'RIFF':
        i = 12
        while i < len(raw):
            cid, size = raw[i:i+4], int.from_bytes(raw[i+4:i+8], 'little')
            if cid == b'fmt ':
                fmt = int.from_bytes(raw[i+8:i+10], 'little'); ch = int.from_bytes(raw[i+10:i+12], 'little')
                sr = int.from_bytes(raw[i+12:i+16], 'little'); bits = int.from_bytes(raw[i+22:i+24], 'little')
                if fmt == 0xFFFE: fmt = int.from_bytes(raw[i+32:i+34], 'little')
            if cid == b'data':
                raw = raw[i+8:i+8+size]; break
            i += 8 + size + (size & 1)
    if bits == 16: a = array.array('h'); a.frombytes(raw[:len(raw)//2*2]); scale = 32768.0
    else: a = array.array('f'); a.frombytes(raw[:len(raw)//4*4]); scale = 1.0
    x = [v/scale for v in a[0::ch]]
    s = next((i for i, v in enumerate(x) if abs(v) > 0.01), len(x)); e = len(x) - next((i for i, v in enumerate(reversed(x)) if abs(v) > 0.01), len(x))
    x = x[s:e]
    t = [i - 1 + (-x[i-1])/(x[i]-x[i-1]) for i in range(1, len(x)) if x[i-1] < 0 <= x[i]]
    hz = (len(t)-1)/((t[-1]-t[0])/sr) if len(t) > 1 else 0
    gaps, run = [], 0
    for i, v in enumerate(x):
        if abs(v) < 1e-4: run += 1
        else:
            if run >= 24: gaps.append((round((s+i-run)/sr, 2), run))
            run = 0
    print(f'{path.split("/")[-2]}/{path.split("/")[-1]}: {sr} Hz {ch} ch {bits} bit, {len(x)/sr:.1f} s of sound, {hz:.2f} Hz, '
          f'gaps >=0.5 ms: {len(gaps)} {gaps[:6]}')
