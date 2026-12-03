# SPDX-License-Identifier: GPL-3.0-only
"""``python -m taudem_fast ...`` runs the installed taudem-fast executable."""

import subprocess
import sys

from taudem_fast import find_taudem_fast_bin


def main() -> int:
    return subprocess.call([find_taudem_fast_bin(), *sys.argv[1:]])


if __name__ == "__main__":
    sys.exit(main())
