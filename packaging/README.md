# Packaging

Lumita ships **unpackaged** (no MSIX): a packaged launch costs ~110 ms per double-click ([spike report §9](../docs/spike-report.md#9-packaging-and-set-default)).

| File | What |
|---|---|
| [`lumita.iss`](lumita.iss) | Inno Setup 6 installer: per user (`%LOCALAPPDATA%\Programs\Lumita`, no admin), Start menu entry, runs `Lumita.exe --register` after install and `--unregister` before removal, offers to open Settings → Default apps at the end. No autostart. |
| [`winget/`](winget) | winget manifest templates for `VaporEx.Lumita` (`InstallerType: inno`, `Scope: user`). Version, URL and SHA-256 are filled in at release. |

The [Release workflow](../.github/workflows/release.yml) builds the installer and a portable zip on `v*` tags, with `SHA256SUMS.txt` and signed build provenance; on pull requests that touch packaging it only builds them (artifact `lumita-installer`).

**Microsoft Store:** the Store accepts unpackaged EXE installers for Win32 apps. Requirements: a versioned HTTPS download URL that doesn't change (the GitHub release asset), silent install switches (Inno: `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`), and code signing of the installer (pending SignPath, as for SyncTa). Submission waits until 0.1 is released.

**Code signing:** not yet; SmartScreen may warn on unsigned builds.
