#!/usr/bin/env python3
"""Generate the Titan Pocket's UI sounds (WAV, 48 kHz mono 16-bit).

Usage: gen-sounds.py OUTDIR

  pop.wav       the lock screen's bubble popping: a quick upward chirp
                with a tiny click, as a bubble's skin snaps
  vol-up.wav    a volume step up: a bright major arpeggio rising to the
                octave (C E G C), quick
  vol-down.wav  a volume step down: a mellow minor arpeggio falling
                (G Eb C), slower and softer: told apart by direction,
                register, timbre and pace, not only major vs minor
  wake.wav      silence: plays while the bubble is held, so the speaker
                amp is on by the time it pops

The speaker sleeps until something plays: titan-speakerd sees the PCM
device open within POLL_MS (200 ms) and needs ~50 ms more to start the
amp, so a sound played to a sleeping speaker would be cut off. Each sound
also comes as NAME-cold.wav, with LEAD_IN s of silence first; the players
pick it when /proc/asound/card0/pcm7p/sub0/status says "closed".

Levels are modest (UI sounds, under media): the speaker's own gain, the
volume keys' level, makes them louder or softer. 48 kHz: the only rate the
speaker path runs at.
"""
import math
import os
import random
import struct
import sys
import wave

RATE = 48000
LEAD_IN = 0.30      # s of silence before a sound played to a sleeping speaker


def write(path, samples):
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", max(-32767, min(32767, int(s * 32767))))
                               for s in samples))


def fade_out(samples, ms=20):
    n = min(len(samples), int(RATE * ms / 1000))
    for i in range(n):
        samples[-1 - i] *= i / n
    return samples


def pop():
    """a chirp from 380 Hz up toward 1.9 kHz in ~20 ms, gone in ~0.1 s, and
    3 ms of soft noise at the start: the skin snapping"""
    rnd = random.Random(7)
    out, phase = [], 0.0
    for i in range(int(RATE * 0.12)):
        t = i / RATE
        f = 380 + 1500 * (1 - math.exp(-t / 0.018))
        phase += 2 * math.pi * f / RATE
        env = min(1.0, t / 0.002) * math.exp(-t / 0.028)
        s = 0.34 * env * math.sin(phase)
        if t < 0.003:
            s += 0.10 * (1 - t / 0.003) * (rnd.random() * 2 - 1)
        out.append(s)
    return fade_out(out, 10)


def bell(f, t, bright=1.0, decay=0.20):
    """a mallet note: the fundamental, an octave and a fourth harmonic that
    fade faster (bright scales them: a glassy note, or a soft round one)"""
    if t < 0:
        return 0.0
    env = min(1.0, t / 0.004)
    return env * (math.exp(-t / decay) * math.sin(2 * math.pi * f * t) +
                  0.35 * bright * math.exp(-t / 0.07) * math.sin(4 * math.pi * f * t) +
                  0.15 * bright * math.exp(-t / 0.03) * math.sin(8 * math.pi * f * t))


def arpeggio(freqs, step, length, level, bright, decay):
    """the notes one after another, step s apart, each ringing on"""
    out = []
    for i in range(int(RATE * length)):
        t = i / RATE
        out.append(level * sum(bell(f, t - k * step, bright, decay)
                               for k, f in enumerate(freqs)))
    return fade_out(out)


C5, EB5, E5, G5, C6 = 523.25, 622.25, 659.26, 783.99, 1046.50


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    sounds = {"pop": pop(),
              # major, rising to the octave: quick and glassy
              "vol-up": arpeggio([C5, E5, G5, C6], 0.055, 0.50, 0.135, 1.0, 0.16),
              # minor, falling: slower, round and softer
              "vol-down": arpeggio([G5, EB5, C5], 0.085, 0.60, 0.155, 0.15, 0.24)}
    lead = [0.0] * int(RATE * LEAD_IN)
    for name, s in sounds.items():
        write(os.path.join(out, name + ".wav"), s)
        write(os.path.join(out, name + "-cold.wav"), lead + s)
    write(os.path.join(out, "wake.wav"), [0.0] * int(RATE * 0.6))


if __name__ == "__main__":
    main()
