# Quill v0.2.3

- **Updates no longer invalidate your database.** Files now stay readable by
  older versions unless you use a feature that needs the newer layout, and a
  file from a newer Quill is refused with a clear message rather than misread.
  Every release now saves a sample database, and the build opens every earlier
  one before a release can ship. See `docs/COMPATIBILITY.md`.
- Fixes a v0.2.0 side effect: any file saved by v0.2.0 to v0.2.2 could no
  longer be opened by v0.1.0. Saving with this version restores that for files
  that use no multi-column index.
- npm package versions now follow the release tag (earlier tags published a
  stale version number).
