# @cryotap/quilldb for Node.js

Quill is an encrypted, injection-resistant, zero-config embedded data store: one
encrypted file, no server. This is its Node.js wrapper (Node 18+).

```
npm install @cryotap/quilldb
```

```js
const { connect } = require('@cryotap/quilldb');
const db = connect('app.quill', process.env.QUILL_KEY);   // a long passphrase
db.execute('make users (name text, age int)');
db.execute('put users name = ?, age = ?', ['Ann', 31]);
db.execute('find users when age > ?', [18]);               // [[1, 'Ann', 31]]
```

Values always go in as `?` parameters; text written into the command itself is
refused, which is what stops injection. The package includes the compiled Quill
library for Linux (x64), macOS (Apple silicon) and Windows (x64). On another
system, build `ffi/` from the repository and set `QUILL_LIB` to the library.

Full guide: https://github.com/Cryotap/Quilldb (see `docs/USAGE.md`).
Public domain, under The Unlicense. Not independently audited.
