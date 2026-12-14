#!/usr/bin/env python3
"""Create an audio file with a sequence of tones, using ffmpeg.

Notes are given in scientific pitch notation (A4 = 440 Hz), with optional
sharps (#) or flats (b): C4, F#3, Bb5.

Example: tones.py -d 100 C4 E4 G4
"""

import argparse
import re
import subprocess
import sys

SEMITONES = {"C": 0, "D": 2, "E": 4, "F": 5, "G": 7, "A": 9, "B": 11}
ACCIDENTALS = {"": 0, "#": 1, "b": -1}
SAMPLE_RATE = 44100
FADE = 0.005  # seconds, avoids clicks between tones


def frequency(note):
    match = re.fullmatch(r"([A-Ga-g])([#b]?)(\d)", note)
    if not match:
        raise argparse.ArgumentTypeError(f"invalid note: {note}")

    name, accidental, octave = match.groups()
    midi = 12 * (int(octave) + 1) + SEMITONES[name.upper()] + ACCIDENTALS[accidental]
    return 440 * 2 ** ((midi - 69) / 12)


def positive_int(value):
    number = int(value)
    if number <= 0:
        raise argparse.ArgumentTypeError("must be greater than zero")
    return number


def filter_graph(frequencies, duration):
    fade = min(FADE, duration / 2)
    # ffmpeg's sine source peaks at 1/8 of full scale, hence the volume boost
    tones = (
        f"sine=frequency={freq:.3f}:sample_rate={SAMPLE_RATE}:duration={duration},"
        f"volume=4,"
        f"afade=t=in:d={fade},"
        f"afade=t=out:st={duration - fade}:d={fade}[t{i}]"
        for i, freq in enumerate(frequencies)
    )
    labels = "".join(f"[t{i}]" for i in range(len(frequencies)))
    return ";".join([*tones, f"{labels}concat=n={len(frequencies)}:v=0:a=1"])


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "-d",
        "--duration",
        type=positive_int,
        required=True,
        help="duration of each tone, in milliseconds",
    )
    parser.add_argument(
        "-o",
        "--output",
        default="tones.wav",
        help="output file, format given by its extension (default: %(default)s)",
    )
    parser.add_argument(
        "frequencies", nargs="+", type=frequency, metavar="NOTE", help="e.g. C4 F#4"
    )
    args = parser.parse_args()

    command = [
        "ffmpeg",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-filter_complex",
        filter_graph(args.frequencies, args.duration / 1000),
        args.output,
    ]
    sys.exit(subprocess.run(command).returncode)


if __name__ == "__main__":
    main()
