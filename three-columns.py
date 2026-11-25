#!/usr/bin/env python3
"""Sort the lines of a text file and print them in 3 centered columns.

Items are laid out row by row: the first line holds items 1, 2, 3,
the second line holds 4, 5, 6, and so on. No line wrapping is applied.
"""

import argparse
from itertools import zip_longest

COLUMNS = 3
GAP = "   "


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", help="text file with one item per line")
    args = parser.parse_args()

    with open(args.file, encoding="utf-8") as f:
        items = sorted(filter(None, map(str.strip, f)))

    rows = [items[i : i + COLUMNS] for i in range(0, len(items), COLUMNS)]
    columns = list(zip_longest(*rows, fillvalue=""))
    widths = [max(map(len, col), default=0) for col in columns]

    print(
        "\n".join(
            GAP.join(cell.center(w) for cell, w in zip(row, widths)).rstrip()
            for row in rows
        )
    )


if __name__ == "__main__":
    main()
