#!/usr/bin/env python3
"""Makes crates/app/assets/sounds/send.mp3, teamrust's own sound for a sent message.

The tone is computed here, nothing is downloaded. The players of the app decode MP3 only, which
the standard library cannot write, so ffmpeg has to be on the PATH.
"""

import math
import struct
import subprocess
import tempfile
import wave
from pathlib import Path

RATE = 44100
SECONDS = 0.11
ATTACK = 0.006
FADE = 0.025
# Quiet: about -18 dB below full scale at the peak.
PEAK = 0.12
FROM_HZ = 620.0
TO_HZ = 990.0
TARGET = Path(__file__).resolve().parent.parent / "crates/app/assets/sounds/send.mp3"


def samples():
    """A short soft blip that glides up and dies away."""
    count = int(RATE * SECONDS)
    phase = 0.0
    for index in range(count):
        time = index / RATE
        share = index / count
        phase += 2 * math.pi * (FROM_HZ + (TO_HZ - FROM_HZ) * share) / RATE
        level = min(time / ATTACK, 1.0, (SECONDS - time) / FADE) * math.exp(-time / 0.05)
        yield int(32767 * PEAK * level * math.sin(phase))


def main():
    TARGET.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as directory:
        source = Path(directory) / "send.wav"
        with wave.open(str(source), "wb") as sound:
            sound.setnchannels(1)
            sound.setsampwidth(2)
            sound.setframerate(RATE)
            sound.writeframes(b"".join(struct.pack("<h", value) for value in samples()))
        subprocess.run(
            [
                "ffmpeg", "-y", "-loglevel", "error", "-i", str(source),
                "-codec:a", "libmp3lame", "-b:a", "64k",
                "-map_metadata", "-1", "-id3v2_version", "0", "-write_xing", "0",
                "-fflags", "+bitexact", "-flags:a", "+bitexact",
                str(TARGET),
            ],
            check=True,
        )
    print(f"{TARGET}: {TARGET.stat().st_size} bytes")


if __name__ == "__main__":
    main()
