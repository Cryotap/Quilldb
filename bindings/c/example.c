#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "quill.h"

static int run(quill_db *db, const char *command) {
    quill_buffer r = quill_run(db, command, strlen(command), NULL, 0, 0);
    int ok = r.len > 0 && r.data[0] != 0;
    if (!ok && r.len > 5)
        printf("error: %.*s\n", (int)(r.len - 5), (const char *)r.data + 5);
    quill_free(r);
    return ok;
}

int main(void) {
    const char *key = getenv("QUILL_KEY");
    if (!key) return puts("set QUILL_KEY"), 1;
    quill_buffer error = {0};
    quill_db *db = quill_open("app.quill", 9, key, strlen(key), &error);
    if (!db) {
        quill_free(error);
        return puts("cannot open"), 1;
    }
    int ok = run(db, "tables");
    puts(ok ? "it works" : "failed");
    quill_close(db);
    return !ok;
}
