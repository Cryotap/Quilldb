/* Fast Python bridge to the Quill C library. Uses only the stable ABI, so one
 * build works on Python 3.10 and later. */
#define Py_LIMITED_API 0x030A0000
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <string.h>

#include "quill.h"

#define MAX_PARAM_BYTES ((size_t)256 * 1024 * 1024)

static PyObject *Error;

/* ---- connection ---- */

/* `users` and `closing` are only touched while holding the GIL, so a close from
 * another thread waits until running commands have finished. */
typedef struct {
    quill_db *db;
    int users;
    int closing;
} Conn;

static void conn_release(Conn *c) {
    if (c->closing && c->users == 0 && c->db) {
        quill_close(c->db);
        c->db = NULL;
    }
}

static void conn_destroy(PyObject *capsule) {
    Conn *c = PyCapsule_GetPointer(capsule, "quill");
    if (c) {
        quill_close(c->db);
        PyMem_Free(c);
    }
}

/* ---- parameters ---- */

typedef struct {
    uint8_t *data;
    size_t len, cap;
} Out;

static int put(Out *o, const void *data, size_t n) {
    if (n > MAX_PARAM_BYTES - o->len) {
        PyErr_SetString(Error, "parameters are too large");
        return -1;
    }
    if (o->len + n > o->cap) {
        size_t cap = o->cap ? o->cap : 256;
        while (cap < o->len + n) cap *= 2;
        uint8_t *grown = PyMem_Realloc(o->data, cap);
        if (!grown) {
            PyErr_NoMemory();
            return -1;
        }
        o->data = grown;
        o->cap = cap;
    }
    memcpy(o->data + o->len, data, n);
    o->len += n;
    return 0;
}

static int put_le(Out *o, uint64_t v, int width) {
    uint8_t b[8];
    for (int i = 0; i < width; i++) b[i] = (uint8_t)(v >> (8 * i));
    return put(o, b, (size_t)width);
}

static int put_value(Out *o, PyObject *v) {
    if (v == Py_None) return put_le(o, 0, 1);
    if (PyBool_Check(v)) return put_le(o, 1, 1) || put_le(o, v == Py_True, 1);
    if (PyLong_Check(v)) {
        int overflow = 0;
        long long n = PyLong_AsLongLongAndOverflow(v, &overflow);
        if (overflow) {
            PyErr_SetString(Error, "integer out of range");
            return -1;
        }
        return put_le(o, 2, 1) || put_le(o, (uint64_t)n, 8);
    }
    if (PyUnicode_Check(v)) {
        Py_ssize_t n;
        const char *s = PyUnicode_AsUTF8AndSize(v, &n);
        if (!s) return -1;
        if ((size_t)n > MAX_PARAM_BYTES) {
            PyErr_SetString(Error, "parameters are too large");
            return -1;
        }
        return put_le(o, 3, 1) || put_le(o, (uint64_t)n, 4) || put(o, s, (size_t)n);
    }
    if (PyFloat_Check(v)) {
        double d = PyFloat_AsDouble(v);
        uint64_t bits;
        memcpy(&bits, &d, 8);
        return put_le(o, 4, 1) || put_le(o, bits, 8);
    }
    PyErr_SetString(Error, "parameters must be None, bool, int, float or str");
    return -1;
}

static int put_row(Out *o, PyObject *row) {
    Py_ssize_t n = PyUnicode_Check(row) ? -1 : PySequence_Size(row);
    if (n < 0 || n > 0xFFFF) {
        PyErr_Clear();
        PyErr_SetString(Error, "parameters must be a list or tuple");
        return -1;
    }
    if (put_le(o, (uint64_t)n, 4)) return -1;
    for (Py_ssize_t i = 0; i < n; i++) {
        PyObject *v = PySequence_GetItem(row, i);
        if (!v) return -1;
        int failed = put_value(o, v);
        Py_DECREF(v);
        if (failed) return -1;
    }
    return 0;
}

/* ---- results ---- */

typedef struct {
    const uint8_t *at, *end;
} In;

static const uint8_t *get(In *in, size_t n) {
    if (n > (size_t)(in->end - in->at)) {
        PyErr_SetString(Error, "bad result from library");
        return NULL;
    }
    const uint8_t *p = in->at;
    in->at += n;
    return p;
}

static int get_le(In *in, int width, uint64_t *v) {
    const uint8_t *p = get(in, (size_t)width);
    if (!p) return -1;
    *v = 0;
    for (int i = 0; i < width; i++) *v |= (uint64_t)p[i] << (8 * i);
    return 0;
}

static PyObject *get_text(In *in) {
    uint64_t n;
    const uint8_t *p;
    if (get_le(in, 4, &n) || !(p = get(in, (size_t)n))) return NULL;
    return PyUnicode_DecodeUTF8((const char *)p, (Py_ssize_t)n, NULL);
}

static PyObject *get_value(In *in) {
    uint64_t kind, v;
    if (get_le(in, 1, &kind)) return NULL;
    switch (kind) {
    case 0:
        Py_RETURN_NONE;
    case 1:
        return get_le(in, 1, &v) ? NULL : PyBool_FromLong((long)v);
    case 2:
        return get_le(in, 8, &v) ? NULL : PyLong_FromLongLong((long long)v);
    case 3:
        return get_text(in);
    case 4: {
        double d;
        if (get_le(in, 8, &v)) return NULL;
        memcpy(&d, &v, 8);
        return PyFloat_FromDouble(d);
    }
    }
    PyErr_SetString(Error, "bad result from library");
    return NULL;
}

static PyObject *decode(const uint8_t *data, size_t len) {
    In in = {data, data + len};
    uint64_t status, columns, rows, count;
    if (get_le(&in, 1, &status)) return NULL;
    if (status == 0) {
        PyObject *message = get_text(&in);
        if (message) {
            PyErr_SetObject(Error, message);
            Py_DECREF(message);
        }
        return NULL;
    }
    if (status == 1)
        return get_le(&in, 8, &count) ? NULL : PyLong_FromUnsignedLongLong(count);

    if (get_le(&in, 4, &columns)) return NULL;
    for (uint64_t i = 0; i < columns; i++) {
        uint64_t n;
        if (get_le(&in, 4, &n) || !get(&in, (size_t)n)) return NULL;
    }
    if (get_le(&in, 4, &rows)) return NULL;
    PyObject *list = PyList_New((Py_ssize_t)rows);
    if (!list) return NULL;
    for (uint64_t r = 0; r < rows; r++) {
        PyObject *tuple = PyTuple_New((Py_ssize_t)columns);
        if (!tuple) goto failed;
        PyList_SetItem(list, (Py_ssize_t)r, tuple);
        for (uint64_t c = 0; c < columns; c++) {
            PyObject *value = get_value(&in);
            if (!value) goto failed;
            PyTuple_SetItem(tuple, (Py_ssize_t)c, value);
        }
    }
    return list;
failed:
    Py_DECREF(list);
    return NULL;
}

/* ---- module ---- */

static PyObject *py_open(PyObject *self, PyObject *args) {
    const char *dir, *key, *anchor = NULL;
    Py_ssize_t dir_len, key_len, anchor_len = 0;
    (void)self;
    if (!PyArg_ParseTuple(args, "y#s#|z#", &dir, &dir_len, &key, &key_len, &anchor, &anchor_len))
        return NULL;

    Conn *c = PyMem_Calloc(1, sizeof *c);
    if (!c) return PyErr_NoMemory();
    quill_buffer error = {0};
    Py_BEGIN_ALLOW_THREADS
    c->db = anchor ? quill_open_checked(dir, (size_t)dir_len, key, (size_t)key_len, anchor,
                                        (size_t)anchor_len, &error)
                   : quill_open(dir, (size_t)dir_len, key, (size_t)key_len, &error);
    Py_END_ALLOW_THREADS
    if (!c->db) {
        PyObject *none = decode(error.data, error.len); /* raises */
        Py_XDECREF(none);
        quill_free(error);
        PyMem_Free(c);
        return NULL;
    }
    PyObject *capsule = PyCapsule_New(c, "quill", conn_destroy);
    if (!capsule) {
        quill_close(c->db);
        PyMem_Free(c);
    }
    return capsule;
}

static PyObject *py_close(PyObject *self, PyObject *capsule) {
    (void)self;
    Conn *c = PyCapsule_GetPointer(capsule, "quill");
    if (!c) return NULL;
    c->closing = 1;
    conn_release(c);
    Py_RETURN_NONE;
}

static PyObject *py_backup(PyObject *self, PyObject *args) {
    PyObject *capsule;
    const char *to;
    Py_ssize_t to_len;
    (void)self;
    if (!PyArg_ParseTuple(args, "Oy#", &capsule, &to, &to_len)) return NULL;
    Conn *c = PyCapsule_GetPointer(capsule, "quill");
    if (!c) return NULL;
    if (c->closing || !c->db) {
        PyErr_SetString(Error, "database is closed");
        return NULL;
    }
    quill_buffer buffer;
    c->users++;
    Py_BEGIN_ALLOW_THREADS
    buffer = quill_backup(c->db, to, (size_t)to_len);
    Py_END_ALLOW_THREADS
    c->users--;
    conn_release(c);
    PyObject *result = decode(buffer.data, buffer.len);
    quill_free(buffer);
    return result;
}

static PyObject *py_anchor(PyObject *self, PyObject *capsule) {
    (void)self;
    Conn *c = PyCapsule_GetPointer(capsule, "quill");
    if (!c) return NULL;
    if (c->closing || !c->db) {
        PyErr_SetString(Error, "database is closed");
        return NULL;
    }
    quill_buffer buffer;
    c->users++;
    Py_BEGIN_ALLOW_THREADS
    buffer = quill_anchor(c->db);
    Py_END_ALLOW_THREADS
    c->users--;
    conn_release(c);
    PyObject *result = decode(buffer.data, buffer.len);
    quill_free(buffer);
    return result;
}

/* run(connection, command, params, many) */
static PyObject *py_run(PyObject *self, PyObject *args) {
    PyObject *capsule, *params, *result = NULL;
    const char *command;
    Py_ssize_t command_len;
    int many;
    (void)self;
    if (!PyArg_ParseTuple(args, "Os#Op", &capsule, &command, &command_len, &params, &many))
        return NULL;
    Conn *c = PyCapsule_GetPointer(capsule, "quill");
    if (!c) return NULL;

    Out out = {0};
    if (many) {
        Py_ssize_t rows = PySequence_Size(params);
        if (rows < 0 || (uint64_t)rows > 0xFFFFFFFFu) {
            PyErr_Clear();
            PyErr_SetString(Error, "rows must be a list");
            goto done;
        }
        if (put_le(&out, (uint64_t)rows, 4)) goto done;
        for (Py_ssize_t i = 0; i < rows; i++) {
            PyObject *row = PySequence_GetItem(params, i);
            if (!row) goto done;
            int failed = put_row(&out, row);
            Py_DECREF(row);
            if (failed) goto done;
        }
    } else if (put_le(&out, 1, 4) || put_row(&out, params)) {
        goto done;
    }

    /* Checked after reading the parameters, which can run Python code. */
    if (c->closing || !c->db) {
        PyErr_SetString(Error, "database is closed");
        goto done;
    }
    quill_buffer buffer;
    c->users++;
    Py_BEGIN_ALLOW_THREADS
    buffer = quill_run(c->db, command, (size_t)command_len, out.data, out.len, many);
    Py_END_ALLOW_THREADS
    c->users--;
    conn_release(c);
    result = decode(buffer.data, buffer.len);
    quill_free(buffer);
done:
    PyMem_Free(out.data);
    return result;
}

static PyMethodDef methods[] = {
    {"open", py_open, METH_VARARGS, NULL},
    {"close", py_close, METH_O, NULL},
    {"run", py_run, METH_VARARGS, NULL},
    {"anchor", py_anchor, METH_O, NULL},
    {"backup", py_backup, METH_VARARGS, NULL},
    {NULL, NULL, 0, NULL},
};

static struct PyModuleDef module = {PyModuleDef_HEAD_INIT, "_quillfast", NULL, -1,
                                    methods, NULL, NULL, NULL, NULL};

PyMODINIT_FUNC PyInit__quillfast(void) {
    PyObject *m = PyModule_Create(&module);
    if (!m) return NULL;
    Error = PyErr_NewException("quill.Error", NULL, NULL);
    if (!Error || PyModule_AddObjectRef(m, "Error", Error)) {
        Py_DECREF(m);
        return NULL;
    }
    return m;
}
