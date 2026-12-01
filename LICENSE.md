# Licence — not yet chosen

Moth has **no licence yet**. Until one is added, no public distribution rights
are granted; this is `LicenseRef-UNLICENSED` in the workspace manifest.

Pick one before first public release. Considerations specific to this project:

- Moth is **clean-room** and vendors no third-party source, so it is **not**
  bound by Sunbird's EUPL or any other project's licence. You are free to choose.
- If you ever decide to reuse EUPL code (e.g. from Sunbird), Moth would then have
  to be EUPL-compatible — decide that deliberately, not by accident.
- Common choices for a project like this: MIT or Apache-2.0 (permissive), or
  GPL-3.0 / EUPL-1.2 (copyleft). A plugin ecosystem often does better under a
  permissive core licence.

When chosen: add the full licence text here (or a top-level `LICENSE` file),
set `license = "<SPDX>"` in the workspace `Cargo.toml`, and update `README.md`.
