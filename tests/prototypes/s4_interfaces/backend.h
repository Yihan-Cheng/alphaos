/* AlphaOS S4-01 ABI specification. Private S4 backend diagnostics implement normal sessions;
 * bounded same-run empty-inode recovery is implemented only by private diagnostics.
 * Full reclaim/integration remain unverified. Not linked into production lwext4.
 * All functions require the external backend execution permit; helpers never reacquire it.
 * Return 0 or positive errno (lwext4 convention). Outputs valid only on success,
 * except *_at's done is always initialized and carries partial progress on error.
 * Tokens validated against mount, slot generation, identity and lifecycle before I/O.
 */
#ifndef ALPHAOS_S4_BACKEND_H
#define ALPHAOS_S4_BACKEND_H
#include <stdint.h>
#include <stddef.h>
typedef struct { uint64_t mount, inode, incarnation; } alpha_file_key;
typedef struct { uint64_t slot, epoch; } alpha_session_token;
typedef struct alpha_mount alpha_mount;
typedef struct alpha_reservation alpha_reservation;
/* reservations include identity/session/error/release slots before namespace mutation.
 * open preserves CREATE/EXCL checks; TRUNC is returned as intent, never applied here. */
int alpha_session_open(alpha_mount *, const char *, uint32_t flags,
    alpha_reservation *, alpha_session_token *, alpha_file_key *, uint32_t *truncate_intent);
int alpha_session_clone(alpha_mount *, const alpha_session_token *,
    alpha_reservation *, alpha_session_token *);
int alpha_session_read_at(alpha_mount *, const alpha_session_token *, uint64_t,
    void *, size_t, size_t *done);
int alpha_session_write_at(alpha_mount *, const alpha_session_token *, uint64_t,
    const void *, size_t, size_t *done);
/* Rust range-change owner must quiesce conflicting operations/mappings before resize. */
int alpha_session_resize(alpha_mount *, const alpha_session_token *, uint64_t);
int alpha_session_flush(alpha_mount *, const alpha_session_token *);
/* release consumes exactly one pin on success and clears token; failure retains token.
 * Rust completion/root owns token until success. Reclaim failure retains identity record. */
int alpha_session_release(alpha_mount *, alpha_session_token *);
/* retry must inspect partial metadata progress, never blindly free the inode again. */
int alpha_reclaim_retry(alpha_mount *, const alpha_file_key *);
int alpha_mount_can_unmount(alpha_mount *);
_Static_assert(sizeof(alpha_file_key) == 24, "FileKey ABI");
_Static_assert(sizeof(alpha_session_token) == 16, "SessionToken ABI");
_Static_assert(offsetof(alpha_file_key, incarnation) == 16, "FileKey layout");
#endif
