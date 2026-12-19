/* Quill C interface. All numbers are little-endian; all text is UTF-8.
 *
 * Value:      u8 type, then: 0 nothing | 1 bool (u8) | 2 int (i64)
 *             | 3 text (u32 length, bytes) | 4 real (f64 bits, little-endian)
 * Parameters: u32 rows, then per row: u32 count, values.  NULL/0 for none.
 * Result:     u8 status, then:
 *             0 error: u32 length, message
 *             1 done:  u64 rows affected (for `put`: the new row's id)
 *             2 rows:  u32 columns, names (u32 length, bytes), u32 rows,
 *                      values row by row
 */
#ifndef QUILL_H
#define QUILL_H
#include <stddef.h>
#include <stdint.h>

typedef struct quill_db quill_db;
typedef struct {
    uint8_t *data;
    size_t len;
} quill_buffer;

/* Returns NULL on failure and puts an error result in *error. */
quill_db *quill_open(const char *path, size_t path_len, const char *key,
                     size_t key_len, quill_buffer *error);
/* Like quill_open, but refuses a file older than `anchor` (rolled back,
   truncated, or a different database). */
quill_db *quill_open_checked(const char *path, size_t path_len, const char *key,
                             size_t key_len, const char *anchor,
                             size_t anchor_len, quill_buffer *error);
/* The anchor as a one-row, one-column text result. Keep it where the database
   file cannot reach it, and update it now and then. */
quill_buffer quill_anchor(const quill_db *db);
/* many = 0: run once. Otherwise repeat for every parameter row, atomically. */
quill_buffer quill_run(const quill_db *db, const char *command,
                       size_t command_len, const uint8_t *params,
                       size_t params_len, int32_t many);
/* Copy to a new encrypted file while the database stays open. */
quill_buffer quill_backup(const quill_db *db, const char *to, size_t to_len);
/* Free every buffer you receive. */
void quill_free(quill_buffer buffer);
void quill_close(quill_db *db);
#endif
