#!/usr/bin/env python
# MISE description="Pin the GPUI and AccessKit fork commits and the matching Rust toolchain"
# USAGE arg "[commit]" help="Full 40-character GPUI fork commit; defaults to the head of the fork's spaceterm branch"
"""Pin the GPUI and AccessKit fork commits and the matching Rust toolchain."""

import sys

from spaceterm_tasks.gpui_bump import BumpCancelled, main

if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except (KeyboardInterrupt, BumpCancelled):
        sys.stderr.write("gpui:bump: cancelled\n")
        raise SystemExit(130) from None
    except BaseException:
        sys.stderr.write("gpui:bump: failed\n")
        raise SystemExit(1) from None
