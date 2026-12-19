"""Builds the fast module: `cargo build --release` in ffi/ first, then
`python setup.py build_ext --inplace` here (needs setuptools and a C compiler)."""
import sys
from pathlib import Path

from setuptools import Extension, setup

root = Path(__file__).resolve().parents[2]
windows = sys.platform == "win32"
# Linked statically, so the module has no separate Quill library to find.
library = root / "ffi" / "target" / "release" / ("quill.lib" if windows else "libquill.a")

setup(
    name="quilldb",
    description="Quill: an encrypted, injection-resistant, zero-config embedded data store",
    url="https://github.com/Cryotap/Quilldb",
    version="0.2.0",
    license="Unlicense",
    ext_modules=[
        Extension(
            "_quillfast",
            ["_quillfast.c"],
            include_dirs=[str(root / "ffi" / "include")],
            extra_objects=[str(library)],
            libraries=["advapi32", "bcrypt", "kernel32", "ntdll", "synchronization", "userenv", "ws2_32"]
            if windows
            else ["m"],
            define_macros=[("Py_LIMITED_API", "0x030A0000")],
            py_limited_api=True,
        )
    ],
    py_modules=["quill", "quill_import", "quill_export"],
)
