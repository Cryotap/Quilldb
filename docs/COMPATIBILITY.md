# Keeping your database valid across updates

The promise: **a database file made by any released version of Quill opens, reads
and accepts writes in every later version.** An update never needs you to export
and re-import your data.

How it is kept:

- **Files stay as old as they can.** A new version writes a newer layout only
  when you use a feature that needs it (today: an index over several columns).
  Until then the file stays readable by older versions too.
- **Newer files are refused clearly, not misread.** If a file needs a feature the
  running Quill does not have, it says "this file was made by a newer version of
  Quill; update Quill to open it". It never guesses.
- **Every release is tested against every earlier one.** Each release saves a
  small sample database (`compat-vX.Y.Z.quill`, attached to the release page).
  The build opens every earlier sample, reads it, writes to a copy of it, and
  checks the unique index still holds. A change that breaks an old file fails the
  build before it can be released.
- **Tests keep the v0.1.0 layout honest.** A copy of the v0.1.0 reader is part of
  the test suite, so the original layout cannot be broken by accident.

What is *not* promised: going **back** after using a new feature. A file with a
multi-column index cannot be opened by v0.1.0 or v0.2.0, so take a `backup`
before trying a new feature if you might return to an older version.
