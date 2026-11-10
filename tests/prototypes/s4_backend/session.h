/* AlphaOS isolated session prototype; original lwext4 source/headers retain their licenses. */
#ifndef ALPHAOS_SESSION_PROTO_H
#define ALPHAOS_SESSION_PROTO_H
#include "alpha_backend.h"
#include <stdbool.h>
#ifndef EBUSY
#define EBUSY 16
#endif
struct ext4_fs;
struct ext4_blockdev;
struct alpha_reservation { uint64_t session, identity; bool valid; };
int alpha_attach(const char *path, alpha_mount **out);
int alpha_reserve(alpha_mount *, alpha_reservation *);
void alpha_unreserve(alpha_mount *, alpha_reservation *);
int alpha_session_key(alpha_mount *, const alpha_session_token *, alpha_file_key *);
int alpha_session_size(alpha_mount *, const alpha_session_token *, uint64_t *);
int alpha_namespace_replace(alpha_mount *, const char *, const char *);
int alpha_detach(alpha_mount *);
void alpha_debug_counters(alpha_mount *, uint32_t *, uint32_t *);
/* Isolated diagnostic injection: fail immediately before bitmap counter commit. */
void alpha_fail_after_bitmap_once(void);
void alpha_arm_next_device_write(void);
int alpha_inode_quarantined(struct ext4_fs *, uint32_t);
int alpha_guard_inode_free(struct ext4_fs *, uint32_t);
void alpha_inode_free_result(struct ext4_fs *, uint32_t, int);
int alpha_after_bitmap_hook(struct ext4_fs *, uint32_t);

enum alpha_recovery_phase { ALPHA_NORMAL, ALPHA_BATCH, ALPHA_ISOLATED, ALPHA_VERIFY };
struct alpha_recovery_view {
    unsigned phase, written_mask, uncertain_mask, active_records, isolated_inodes, isolated_metadata;
    uint64_t serial, error_seq;
    size_t used_bytes, peak_bytes, record_bytes, pool_bytes, coordination_bytes;
    int first_error;
    unsigned completed_batches;
    uint64_t released_data_blocks;
};
size_t alpha_coordination_bytes(void);
int alpha_recovery_enable(alpha_mount *);
/* Opt-in direct-only, aligned final reclaim. EAGAIN means mount owns MORE work;
 * tick must continue using the same serial, independently of the initiating token. */
int alpha_recovery_enable_direct_tail(alpha_mount *);
int alpha_recovery_test_direct_inode(alpha_mount *,const alpha_session_token *);
int alpha_recovery_set_budget(alpha_mount *,size_t);
int alpha_recovery_status(alpha_mount *,struct alpha_recovery_view *);
int alpha_recovery_tick(alpha_mount *,uint64_t);
int alpha_recovery_admit(alpha_mount *);
int alpha_recovery_leave(alpha_mount *);
int alpha_recovery_memory_hold(alpha_mount *);
int alpha_recovery_memory_leave(alpha_mount *);
int alpha_recovery_entry_guard(struct ext4_fs *);
int alpha_recovery_io_guard(struct ext4_fs *);
int alpha_recovery_cache_miss_guard(struct ext4_fs *);
int alpha_recovery_test_cache_miss(alpha_mount *);
int alpha_recovery_test_blocks(alpha_mount *,const alpha_session_token *,uint64_t *,unsigned);
int alpha_recovery_write_guard(struct ext4_fs *,const void *,uint64_t,uint32_t);
int alpha_recovery_test_hold_cache(alpha_mount *,const alpha_session_token *);
int alpha_recovery_test_release_cache(alpha_mount *);
int alpha_recovery_probe_blocked(alpha_mount *,unsigned);
int alpha_recovery_barrier(struct ext4_blockdev *);
struct ext4_sblock;
struct ext4_bgroup;
struct ext4_block_group_ref;
int alpha_recovery_group_ref(struct ext4_fs *,uint32_t,struct ext4_block_group_ref *);
void alpha_recovery_bg_checksum(struct ext4_sblock *,uint32_t,struct ext4_bgroup *);
void alpha_recovery_sb_checksum(struct ext4_sblock *);
struct ext4_inode;
void alpha_recovery_inode_checksum(struct ext4_fs *,uint32_t,struct ext4_inode *);
int alpha_recovery_inode_valid(struct ext4_fs *,uint32_t,struct ext4_inode *);
int alpha_recovery_bitmap_valid(struct ext4_sblock *,struct ext4_bgroup *,void *);
int alpha_recovery_block_bitmap_valid(struct ext4_sblock *,struct ext4_bgroup *,void *);
#endif
