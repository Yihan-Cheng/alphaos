/* AlphaOS new code, included in the privately exported ext4.c translation unit.
 * All accesses require one external backend execution permit. No internal locks or allocation.
 */
#include "session.h"
#include <limits.h>
#include <errno.h>
#include <ext4_bitmap.h>
#define ALPHA_IDENTITIES 8192
#define ALPHA_SESSIONS 8192
struct alpha_identity {
    struct ext4_mountpoint *mp;
    uint32_t inode, pins;
    uint64_t incarnation;
    unsigned state; /* 0 free, 1 live, 2 reclaiming, 3 uncertain quarantine */
    bool reserved;
};
struct alpha_session {
    alpha_mount *mount;
    uint64_t epoch;
    uint32_t identity;
    bool live, reserved;
    int flags;
};
struct alpha_recovery_record;
static int alpha_recovery_begin(alpha_mount *,unsigned,struct alpha_identity *);
struct alpha_mount {
    struct ext4_mountpoint *mp;
    uint64_t id;
    bool live;
    bool recovery_enabled, recovery_io_owner, recovery_tail_enabled;
    unsigned recovery_phase, admitted, memory_accesses;
    size_t recovery_budget, recovery_peak;
    uint64_t recovery_serial, recovery_error_seq;
    int recovery_error;
    struct alpha_recovery_record *recovery;
};
static struct alpha_mount alpha_mounts[CONFIG_EXT4_MOUNTPOINTS_COUNT];
static struct alpha_identity alpha_ids[ALPHA_IDENTITIES];
static struct alpha_session alpha_sessions[ALPHA_SESSIONS];
static uint64_t alpha_incarnation, alpha_mount_counter;
static bool alpha_bitmap_inject;
static struct alpha_identity *alpha_find(struct ext4_fs *fs, uint32_t inode) {
    for (unsigned i=0; i<ALPHA_IDENTITIES; i++)
        if (alpha_ids[i].state && &alpha_ids[i].mp->fs==fs && alpha_ids[i].inode==inode)
            return &alpha_ids[i];
    return NULL;
}
static bool alpha_pinned(struct ext4_mountpoint *mp, uint32_t inode) {
    struct alpha_identity *id=alpha_find(&mp->fs,inode);
    return id && (id->pins || id->state!=1);
}
int alpha_guard_inode_free(struct ext4_fs *fs, uint32_t inode) {
    struct alpha_identity *id=alpha_find(fs,inode);
    return id && (id->pins || id->state==3) ? EBUSY : EOK;
}
int alpha_inode_quarantined(struct ext4_fs *fs, uint32_t inode) {
    struct alpha_identity *id=alpha_find(fs,inode);
    return id && id->state==3;
}
void alpha_inode_free_result(struct ext4_fs *fs, uint32_t inode, int result) {
    struct alpha_identity *id=alpha_find(fs,inode);
    if (!id) return;
    if (!result) { id->state=0; id->pins=0; }
    else id->state=3;
}
void alpha_fail_after_bitmap_once(void) { alpha_bitmap_inject=true; }
int alpha_after_bitmap_hook(struct ext4_fs *fs, uint32_t inode) {
    (void)fs; (void)inode;
    if (alpha_bitmap_inject) { alpha_bitmap_inject=false; alpha_arm_next_device_write(); }
    return EOK;
}

static int alpha_guard_unmount(struct ext4_mountpoint *mp) {
    if(alpha_recovery_entry_guard(&mp->fs))return EBUSY;
    for(unsigned i=0;i<ALPHA_IDENTITIES;i++)
        if(alpha_ids[i].state && alpha_ids[i].mp==mp && (alpha_ids[i].pins || alpha_ids[i].state!=1))return EBUSY;
    return EOK;
}
static void alpha_after_umount(struct ext4_mountpoint *mp) {
    for(unsigned i=0;i<ALPHA_IDENTITIES;i++)if(alpha_ids[i].mp==mp)alpha_ids[i].state=0;
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++)if(alpha_mounts[i].mp==mp)alpha_mounts[i].live=false;
}

int alpha_recovery_entry_guard(struct ext4_fs *fs) {
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++)
        if(alpha_mounts[i].live && &alpha_mounts[i].mp->fs==fs && alpha_mounts[i].recovery_phase!=ALPHA_NORMAL)return EBUSY;
    return EOK;
}
int alpha_recovery_io_guard(struct ext4_fs *fs) {
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++)
        if(alpha_mounts[i].live && &alpha_mounts[i].mp->fs==fs && alpha_mounts[i].recovery_phase!=ALPHA_NORMAL)return EBUSY;
    return EOK;
}
