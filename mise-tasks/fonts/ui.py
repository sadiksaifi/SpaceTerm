#!/usr/bin/env python
# MISE description="Extract the brand artwork's fonts from the pinned Inter archive"
# USAGE arg "<archive>" help="Inter-4.1.zip from the official Inter 4.1 release"
# USAGE flag "--check" help="Verify the committed fonts without changing files"
"""Extract the brand artwork's fonts from the pinned Inter archive."""

import argparse
from pathlib import Path

from spaceterm_tasks import main
from spaceterm_tasks.fonts import UI, prepare

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    main(lambda: prepare(UI, args.archive, args.check))
