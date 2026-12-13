# Official Agent Daemon image notices

The installed directory is `/usr/share/doc/metheus`. `LICENSE` there covers the Metheus code. Keep that directory, `/usr/share/doc`, `/usr/share/common-licenses` and the Python distribution intact. The desktop app, Cua, Recall model and Rust build toolchain are outside this runtime image.

## Debian Bookworm

`debian.tsv` lists installed binary package, binary version, source package and source version, in that order. `openbox.tsv` uses those columns for the extracted Openbox binary, configuration and Clearlooks theme. Its license is in `/usr/share/doc/openbox/copyright`. Read `/usr/share/doc/PACKAGE/copyright` for each package, including `chromium`, `chromium-sandbox`, `tini`, `tigervnc-standalone-server`, GTK, fonts and their dependencies. Follow shared license references into `/usr/share/common-licenses`. Chromium also exposes bundled component credits at `chrome://credits` in a full Chromium installation.

With matching Debian `deb-src` entries enabled on a separate machine, use `apt-get source --download-only 'SOURCE=SOURCE_VERSION'` for each distinct source pair. Retain and verify the signed `.dsc`, upstream tarballs and Debian patches. For superseded versions use `https://snapshot.debian.org/package/SOURCE/` with the exact version, including any epoch. Consult the package copyright file for non-Debian sources. Debian's pool alone does not guarantee continued availability.

## Daemon and Rust

The image builds `metheus-agent-daemon` and `pair-device` from the Agent Daemon package and `metheus-bot-screen-executor` from its own package, with default features disabled. `rust/compiler.txt`, `rust/COPYRIGHT-library.html` and `rust/licenses/` identify the compiler and bundled standard library terms. The matching Rust source is available from `https://github.com/rust-lang/rust` at the compiler commit. `rust/crates.tsv` combines both packages’ locked normal dependencies excluding proc macros and workspace members. Its columns are name, version, declared license expression, source archive URL and SHA-256 from Cargo.lock. It is a conservative inventory, not a linker map. Check each `rust/NAME-VERSION/` for license texts and notices, including multi-license and third-party terms. The original archives alongside these directories provide the unmodified MPL-2.0 sources, including `selectors`, `cssparser` and `dtoa-short`. The selectors license text comes from cssparser. The in-file MPL notices are in the archive.

Where packages omit the repository license, the corresponding `REVISION.LICENSE` files come from the revisions in their published `.cargo_vcs_info.json` files.

- https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/LICENSE
- https://github.com/specta-rs/specta/blob/82278bb5fef379b755af41b831ae3d3533e55b39/LICENSE

## Prebuilt tools

The Docker build verifies the architecture-specific archives against the SHA-256 values in `deploy/agent-daemon/runtimes.py`. Retain that file with the release's source. `mise/` and `uv/` contain license texts at their upstream relative paths from the following releases, including vendored components.

- [mise v2026.3.10](https://github.com/jdx/mise/tree/v2026.3.10) and [release archives](https://github.com/jdx/mise/releases/tag/v2026.3.10)
- [uv 0.11.1](https://github.com/astral-sh/uv/tree/0.11.1) and [release archives](https://github.com/astral-sh/uv/releases/tag/0.11.1)

Run `gzip -dc tool-crates.txt.gz` for the registry package index and numbered notice texts. Each tab-separated row gives name, version, tool lockfiles, declared license, SHA-256 and notice numbers. Retrieve **exact source** from `https://static.crates.io/crates/NAME/NAME-VERSION.crate` and verify its checksum. This includes MPL packages such as astral-pubgrub and astral-version-ranges. The union of both release lockfiles deliberately includes build, test, optional and other platform dependencies. It does not prove all listed packages were linked or identify every non-Cargo input of a prebuilt binary.

To regenerate from a checkout with Python 3.11 or newer, run `python3 deploy/agent-daemon/tool_notices.py > tools.txt` and `gzip -n -9 -c tools.txt > deploy/agent-daemon/notices/tool-crates.txt.gz`. This downloads the two pinned lockfiles, their registry archives and additional release-revision license files listed in `tool-sources.tsv` (package, URL, SHA-256). Texts are deduplicated after whitespace normalization. Where no standalone text was found the generator uses the applicable Apache or Mozilla license, or the standard MIT grant with authors identified from the crate manifest. The author-based MIT entries are bisection 0.1.0, cache_control 0.2.0, clx 1.3.0, seahash 4.1.0 and sigchld 0.2.4. Check missing upstream copyright statements and the exact binaries before redistribution. The difflib 0.4.0 archive lacks VCS metadata. Its notice comes from commit `31ea2a24` matching the shipped Rust sources and original manifest after normalizing line endings.

## Python

The uv-managed interpreter is [CPython 3.13.12](https://www.python.org/ftp/python/3.13.12/) from [python-build-standalone 20260320](https://github.com/astral-sh/python-build-standalone/releases/tag/20260320). Inspect the installed `BUILD` under `/opt/desktop/python/cpython-3.13.12-*` and keep `lib/python3.13/LICENSE.txt` and `lib/python3.13/site-packages/pip-*.dist-info/licenses/` including its vendor tree. `python/` retains the [standalone release's license set](https://github.com/astral-sh/python-build-standalone/tree/20260320), including libedit, libffi, OpenSSL, Tcl/Tk, SQLite and compression library notices. The set spans more configurations than this image. See the release's [source archive and checksum list](https://github.com/astral-sh/python-build-standalone/blob/20260320/pythonbuild/downloads.py) and build scripts for the underlying libraries. Verify the build stamp and update these materials if the interpreter distribution changes.

## Before distributing a copy

Keep the exact build revision, Dockerfile, patches, configuration, scripts, tool versions, base image digest and per-architecture inventories. Review the actual component licenses and any modifications. Provide the required corresponding source, including applicable build and installation scripts, under the applicable license terms. For downloadable binaries, make the matching source available alongside them and keep it available for the required period. Retain required attribution, change notices and any applicable relinking or installation information. Check the selected terms of multi-licensed components. These upstream pointers help assemble the materials. They do not constitute a source offer or redistribution clearance.
