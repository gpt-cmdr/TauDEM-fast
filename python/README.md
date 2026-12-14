# taudem-fast

`taudem-fast` is a fast Rust port of [TauDEM](https://github.com/dtarb/TauDEM)
by David Tarboton, Utah State University — terrain analysis: PitRemove, D8FlowDir,
AreaD8, Threshold, StreamNet, DinfFlowDir and AreaDinf, plus a `delineate` command
that goes from a DEM to cloud-optimized GeoTIFF rasters and GeoParquet streams
and catchments.

This package installs the `taudem-fast` executable for Windows x64 and Linux
x86_64. The executable is the one published on the
[GitHub release](https://github.com/gpt-cmdr/TauDEM-fast/releases) of the same
version.

```sh
pip install taudem-fast
taudem-fast --help
```

From Python, locate the executable without relying on `PATH`:

```python
from taudem_fast import find_taudem_fast_bin
exe = find_taudem_fast_bin()
```

[ras-commander](https://pypi.org/project/ras-commander/) and
[hms-commander](https://pypi.org/project/hms-commander/) install this package
and use it by default.

TauDEM-fast is licensed under GPL-3.0-only, like upstream TauDEM. Upstream
TauDEM and third-party notices (including `taudem-fast-terrio`) are bundled in
the wheel's `.dist-info/licenses/` directory; see `THIRD_PARTY_NOTICES.md` and
`licenses/taudem-fast-terrio/` in the source repository.
