# SPDX-License-Identifier: GPL-3.0-only
"""Locate the ``taudem-fast`` executable installed by this wheel.

The wheel carries the release binary as a script, so pip puts it in the
environment's scripts directory (``Scripts`` on Windows, ``bin`` elsewhere).
Python callers use :func:`find_taudem_fast_bin` instead of relying on ``PATH``,
which may not include that directory when the environment is not activated.
"""

from __future__ import annotations

import os
import sys
import sysconfig

__all__ = ["find_taudem_fast_bin", "__version__"]

__version__ = "0.1.2"

_EXE = "taudem-fast" + (sysconfig.get_config_var("EXE") or (".exe" if os.name == "nt" else ""))


def _candidates() -> list[str]:
    dirs = [sysconfig.get_path("scripts")]
    user_scheme = {"nt": "nt_user", "posix": "posix_user"}.get(os.name)
    if sys.platform == "darwin" and getattr(sys, "_framework", None):
        user_scheme = "osx_framework_user"
    if user_scheme:
        try:
            dirs.append(sysconfig.get_path("scripts", scheme=user_scheme))
        except KeyError:
            pass
    # A --target or PYTHONPATH install keeps <target>/bin next to the package.
    dirs.append(os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(__file__))), "bin"))
    return [os.path.join(d, _EXE) for d in dirs if d]


def find_taudem_fast_bin() -> str:
    """Return the path of the installed ``taudem-fast`` executable.

    Raises FileNotFoundError when the executable is missing, for example when
    the package was installed without its scripts.
    """
    for path in _candidates():
        if os.path.isfile(path):
            return path
    raise FileNotFoundError(f"{_EXE} not found in: " + ", ".join(_candidates()))
