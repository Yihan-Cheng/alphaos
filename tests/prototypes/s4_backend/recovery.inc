/* AlphaOS bounded in-memory FORWARD recovery, enabled only in isolated prototype tests.
 * Scope: empty-inode final release; opt-in dense aligned direct-tail reclaim
 * (at most 12 blocks in the inode group, no external xattr/tree).
 * Synchronous host callbacks have no I/O outstanding after return, including EIO.
 * All ordinary backend entry, low alloc/free and old-cache writeout are gated.
 */
#include <ext4_ialloc.h>
#include <ext4_balloc.h>
#define ALPHA_RECOVERY_BYTES 4096u
#define ALPHA_RECOVERY_TARGETS 4u
#define ALPHA_RECOVERY_RECORD_LIMIT (40u*1024u)
union alpha_image { uint64_t align; unsigned char bytes[ALPHA_RECOVERY_BYTES]; };
struct alpha_recovery_record {
    bool active, begun, is_tail, pending_prepare;
    unsigned completed_batches;
    uint64_t data_lba, released_data_blocks;
    int first_error;
    uint64_t serial, mount_id, incarnation, session_epoch;
    unsigned identity_slot, session_slot, written_mask, uncertain_mask;
    uint32_t inode, bgid, bit, bg_offset, inode_offset;
    uint64_t lba[4];
    struct ext4_block final_bitmap; /* pre-reserved before the first tail mutation */
    struct ext4_block cache[3]; /* pin bitmap, descriptor and inode-table buffers */
    struct ext4_sblock before_sb, target_sb;
    union alpha_image before[4], target[4], verify;
};
_Static_assert(sizeof(struct alpha_recovery_record)<=ALPHA_RECOVERY_RECORD_LIMIT,"bounded record");
_Static_assert(CONFIG_EXT4_MOUNTPOINTS_COUNT<=2,"prototype supports at most two recovery roots");
_Static_assert(CONFIG_BLOCK_DEV_CACHE_SIZE==16,"prototype cache configuration is fixed");
static struct alpha_recovery_record alpha_recovery_records[CONFIG_EXT4_MOUNTPOINTS_COUNT];
_Static_assert(sizeof(alpha_recovery_records)<=80u*1024u,"global recovery pool cap");
static uint64_t alpha_global_recovery_serial;

static bool alpha_cache_quiet(struct ext4_bcache *bc) {
    /* Bounded traversal avoids relying on private RB_GENERATE functions. */
    struct ext4_buf *stack[CONFIG_BLOCK_DEV_CACHE_SIZE];unsigned n=0;
    struct ext4_buf *node=RB_ROOT(&bc->lba_root);
    while(node || n) {
        while(node){if(n==CONFIG_BLOCK_DEV_CACHE_SIZE)return false;stack[n++]=node;node=RB_LEFT(node,lba_node);}
        node=stack[--n];
        if(node->refctr || node->on_dirty_list || node->end_write || node->lba==0 ||
           ext4_bcache_test_flag(node,BC_DIRTY) || ext4_bcache_test_flag(node,BC_TMP))return false;
        node=RB_RIGHT(node,lba_node);
    }
    return true;
}
static int alpha_recovery_drop_clean_pins(struct alpha_recovery_record *r,struct ext4_blockdev *bd) {
    for(unsigned i=0;i<3;i++)if(r->cache[i].lb_id) {
        /* Retained buffers are verified clean/uptodate here; this cannot issue old writes. */
        int e=ext4_block_set(bd,&r->cache[i]);if(e)return e;
    }
    return EOK;
}
static int alpha_recovery_fail(alpha_mount *m,int error) {
    struct alpha_recovery_record *r=m->recovery;
    if(!r->first_error) {
        r->first_error=error;m->recovery_error=error;
        /* Reserved before first mutation, increment once for this batch, never on retry. */
        m->recovery_error_seq++;
    }
    m->recovery_phase=ALPHA_ISOLATED;
    return error;
}
int alpha_recovery_enable(alpha_mount *m) {
    int e=alpha_valid(m);if(e)return e;
    if(m->recovery_phase!=ALPHA_NORMAL)return EBUSY;
    m->recovery_enabled=true;m->recovery_budget=sizeof(struct alpha_recovery_record);return EOK;
}
int alpha_recovery_enable_direct_tail(alpha_mount *m) {
    int e=alpha_recovery_enable(m);if(e)return e;
    m->recovery_tail_enabled=true;return EOK;
}
int alpha_recovery_test_direct_inode(alpha_mount *m,const alpha_session_token *token) {
    ext4_file file;int e=alpha_file(m,token,&file);if(e)return e;
    struct ext4_inode_ref ref;e=ext4_fs_get_inode_ref(&m->mp->fs,file.inode,&ref);if(e)return e;
    if(ext4_inode_get_size(&m->mp->fs.sb,ref.inode) || ext4_inode_get_blocks_count(&m->mp->fs.sb,ref.inode)) {
        ext4_fs_put_inode_ref(&ref);return EBUSY;
    }
    ext4_inode_set_flags(ref.inode,ext4_inode_get_flags(ref.inode)&~EXT4_INODE_FLAG_EXTENTS);
    memset(ref.inode->blocks,0,sizeof(ref.inode->blocks));ref.dirty=true;
    return ext4_fs_put_inode_ref(&ref);
}
int alpha_recovery_set_budget(alpha_mount *m,size_t bytes) {
    int e=alpha_valid(m);if(e)return e;
    if(m->recovery_phase!=ALPHA_NORMAL)return EBUSY;
    m->recovery_budget=bytes;return EOK;
}
int alpha_recovery_admit(alpha_mount *m) {
    if(alpha_valid(m))return ESTALE;
    if(m->recovery_phase!=ALPHA_NORMAL)return EBUSY;
    if(m->admitted==UINT_MAX)return EOVERFLOW;
    m->admitted++;return EOK;
}
int alpha_recovery_leave(alpha_mount *m) {if(!m->admitted)return EINVAL;m->admitted--;return EOK;}
int alpha_recovery_memory_hold(alpha_mount *m) {
    if(alpha_valid(m))return ESTALE;
    if(m->recovery_phase!=ALPHA_NORMAL)return EBUSY;
    if(m->memory_accesses==UINT_MAX)return EOVERFLOW;
    m->memory_accesses++;return EOK;
}
int alpha_recovery_memory_leave(alpha_mount *m) {if(!m->memory_accesses)return EINVAL;m->memory_accesses--;return EOK;}
int alpha_recovery_status(alpha_mount *m,struct alpha_recovery_view *out) {
    if(alpha_valid(m)||!out)return ESTALE;
    struct alpha_recovery_record *r=m->recovery;
    *out=(struct alpha_recovery_view){.phase=m->recovery_phase,.serial=m->recovery_serial,
        .error_seq=m->recovery_error_seq,.first_error=m->recovery_error,
        .record_bytes=sizeof(*r),.pool_bytes=sizeof(alpha_recovery_records),
        .coordination_bytes=alpha_coordination_bytes(),.peak_bytes=m->recovery_peak};
    if(r){out->written_mask=r->written_mask;out->uncertain_mask=r->uncertain_mask;
        out->completed_batches=r->completed_batches;out->released_data_blocks=r->released_data_blocks;}
    if(r && r->active) {
        out->written_mask=r->written_mask;out->uncertain_mask=r->uncertain_mask;
        out->completed_batches=r->completed_batches;out->released_data_blocks=r->released_data_blocks;
        out->active_records=1;out->used_bytes=sizeof(*r);out->isolated_inodes=1;out->isolated_metadata=4;
    }
    return EOK;
}
static int alpha_recovery_identity(alpha_mount *m,struct alpha_recovery_record *r) {
    struct alpha_session *s=&alpha_sessions[r->session_slot];struct alpha_identity *id=&alpha_ids[r->identity_slot];
    if(!r->active || m->id!=r->mount_id || id->mp!=m->mp || id->inode!=r->inode ||
       id->incarnation!=r->incarnation || !s->live || s->mount!=m || s->epoch!=r->session_epoch ||
       s->identity!=r->identity_slot || id->pins!=1)return ESTALE;
    return EOK;
}
static int alpha_recovery_prepare(alpha_mount *m,struct alpha_recovery_record *r) {
    struct ext4_fs *fs=&m->mp->fs;struct ext4_blockdev *bd=fs->bdev;
    struct ext4_block_group_ref group={0};struct ext4_inode_ref inode={0};
    int e=alpha_recovery_group_ref(fs,r->bgid,&group);if(e)return e;
    if(ext4_bg_has_flag(group.block_group,EXT4_BLOCK_GROUP_BLOCK_UNINIT) ||
       ext4_bg_has_flag(group.block_group,EXT4_BLOCK_GROUP_INODE_UNINIT)){e=ENOTSUP;goto done;}
    e=ext4_fs_get_inode_ref(fs,r->inode,&inode);if(e){inode.block.lb_id=0;goto done;}
    if(!alpha_recovery_inode_valid(fs,r->inode,inode.inode)){e=EUCLEAN;goto done;}
    if(ext4_inode_type(&fs->sb,inode.inode)!=EXT4_INODE_MODE_FILE ||
       ext4_inode_get_links_cnt(inode.inode)!=0 || ext4_inode_get_size(&fs->sb,inode.inode)!=0 ||
       ext4_inode_get_blocks_count(&fs->sb,inode.inode)!=0 || ext4_inode_get_file_acl(inode.inode,&fs->sb)!=0){e=ENOTSUP;goto done;}
    if(ext4_inode_has_flag(inode.inode,EXT4_INODE_FLAG_EXTENTS)) {
        uint32_t first=to_le32(inode.inode->blocks[0]),second=to_le32(inode.inode->blocks[1]);
        if((first&0xffff)!=0xf30a || (first>>16)!=0 || (second>>16)!=0){e=ENOTSUP;goto done;}
    } else for(unsigned i=0;i<15;i++)if(inode.inode->blocks[i]){e=ENOTSUP;goto done;}
    r->lba[3]=inode.block.lb_id;
    r->inode_offset=(uint32_t)((unsigned char *)inode.inode-inode.block.data);
    if(r->inode_offset+ext4_get16(&fs->sb,inode_size)>4096){e=ENOTSUP;goto done;}
    r->cache[2]=inode.block;inode.block.lb_id=0;
    r->lba[0]=ext4_bg_get_inode_bitmap(group.block_group,&fs->sb);
    r->lba[1]=group.block.lb_id;r->lba[2]=0;
    if(!r->lba[0] || r->lba[0]==r->lba[1] || r->lba[3]==r->lba[0] || r->lba[3]==r->lba[1]){e=ENOTSUP;goto done;}
    e=ext4_block_get(bd,&r->cache[0],r->lba[0]);if(e)goto done;
    r->cache[1]=group.block;group.block.lb_id=0;
    r->bg_offset=(uint32_t)((unsigned char *)group.block_group-r->cache[1].data);
    if(r->bg_offset+ext4_sb_get_desc_size(&fs->sb)>4096){e=ENOTSUP;goto done;}
    for(unsigned i=0;i<4;i++) {
        e=ext4_blocks_get_direct(bd,r->before[i].bytes,r->lba[i],1);if(e)goto done;
        unsigned cache_index=i==3?2:i;
        if(i!=2 && (r->cache[cache_index].buf->refctr!=1 || ext4_bcache_test_flag(r->cache[cache_index].buf,BC_DIRTY) ||
           memcmp(r->before[i].bytes,r->cache[cache_index].data,4096))){e=EUCLEAN;goto done;}
        memcpy(r->target[i].bytes,r->before[i].bytes,4096);
    }
    if(!ext4_bmap_is_bit_set(r->before[0].bytes,r->bit)){e=EUCLEAN;goto done;}
    uint32_t free_bits=0,count=ext4_inodes_in_group_cnt(&fs->sb,r->bgid);
    for(uint32_t i=0;i<count;i++)if(ext4_bmap_is_bit_clr(r->before[0].bytes,i))free_bits++;
    struct ext4_bgroup *bg=(void *)(r->target[1].bytes+r->bg_offset);
    if(!alpha_recovery_bitmap_valid(&fs->sb,bg,r->before[0].bytes)){e=EUCLEAN;goto done;}
    struct ext4_sblock *disk_sb=(void *)(r->before[2].bytes+EXT4_SUPERBLOCK_OFFSET);
    if(!ext4_sb_check(disk_sb) || memcmp(disk_sb->uuid,fs->sb.uuid,sizeof(fs->sb.uuid))){e=EUCLEAN;goto done;}
    if(free_bits!=ext4_bg_get_free_inodes_count(bg,&fs->sb) || free_bits==count){e=EUCLEAN;goto done;}
    r->before_sb=fs->sb;r->target_sb=fs->sb;
    uint32_t total=ext4_get32(&fs->sb,free_inodes_count);
    if(total>=ext4_get32(&fs->sb,inodes_count)){e=EUCLEAN;goto done;}
    ext4_bmap_bit_clr(r->target[0].bytes,r->bit);
    ext4_bg_set_free_inodes_count(bg,&r->target_sb,free_bits+1);
    ext4_ialloc_set_bitmap_csum(&r->target_sb,bg,r->target[0].bytes);
    alpha_recovery_bg_checksum(&r->target_sb,r->bgid,bg);
    ext4_set32(&r->target_sb,free_inodes_count,total+1);
    alpha_recovery_sb_checksum(&r->target_sb);
    memcpy(r->target[2].bytes+EXT4_SUPERBLOCK_OFFSET,&r->target_sb,sizeof(r->target_sb));
    struct ext4_inode *target_inode=(void *)(r->target[3].bytes+r->inode_offset);
    ext4_inode_set_del_time(target_inode,UINT32_MAX);
    alpha_recovery_inode_checksum(fs,r->inode,target_inode);
    return EOK;
done:
    if(inode.block.lb_id)ext4_fs_put_inode_ref(&inode);
    if(group.block.lb_id)ext4_block_set(bd,&group.block);
    return e;
}

/* Direct, dense, block-aligned files only. No original free/truncate is invoked. */
static int alpha_recovery_prepare_tail(alpha_mount *m,struct alpha_recovery_record *r) {
    struct ext4_fs *fs=&m->mp->fs;struct ext4_sblock *sb=&fs->sb;struct ext4_blockdev *bd=fs->bdev;
    struct ext4_inode_ref inode={0};struct ext4_block_group_ref group={0};
    int e=ext4_fs_get_inode_ref(fs,r->inode,&inode);if(e)return e;
    uint64_t size=ext4_inode_get_size(sb,inode.inode),blocks=ext4_inode_get_blocks_count(sb,inode.inode);
    if(!alpha_recovery_inode_valid(fs,r->inode,inode.inode)){e=EUCLEAN;goto done;}
    if(ext4_inode_type(sb,inode.inode)!=EXT4_INODE_MODE_FILE || ext4_inode_get_links_cnt(inode.inode) ||
       ext4_inode_get_file_acl(inode.inode,sb) || ext4_inode_has_flag(inode.inode,EXT4_INODE_FLAG_EXTENTS) ||
       !size || size%4096 || size>12u*4096u || blocks!=size/512){e=ENOTSUP;goto done;}
    unsigned count=(unsigned)(size/4096);
    for(unsigned i=0;i<15;i++) {
        uint32_t addr=to_le32(inode.inode->blocks[i]);
        if(i>=count){if(addr){e=ENOTSUP;goto done;}continue;}
        if(!addr || addr>=ext4_sb_get_blocks_cnt(sb)){e=EUCLEAN;goto done;}
        /* All future batches reuse the same four preloaded cache buffers. */
        if(ext4_balloc_get_bgid_of_block(sb,addr)!=(r->inode-1)/ext4_get32(sb,inodes_per_group)){e=ENOTSUP;goto done;}
        for(unsigned j=0;j<i;j++)if(inode.inode->blocks[i]==inode.inode->blocks[j]){e=EUCLEAN;goto done;}
    }
    r->data_lba=to_le32(inode.inode->blocks[count-1]);
    r->bgid=ext4_balloc_get_bgid_of_block(sb,r->data_lba);
    r->bit=ext4_fs_addr_to_idx_bg(sb,r->data_lba);
    uint32_t group_blocks=ext4_blocks_in_group_cnt(sb,r->bgid);
    if(!group_blocks || group_blocks>32768 || r->bit>=group_blocks){e=ENOTSUP;goto done;}
    e=alpha_recovery_group_ref(fs,r->bgid,&group);if(e)goto done;
    if(ext4_bg_has_flag(group.block_group,EXT4_BLOCK_GROUP_BLOCK_UNINIT)){e=ENOTSUP;goto done;}
    r->lba[0]=ext4_bg_get_block_bitmap(group.block_group,sb);r->lba[1]=group.block.lb_id;
    r->lba[2]=0;r->lba[3]=inode.block.lb_id;
    uint64_t table=ext4_bg_get_inode_table_first_block(group.block_group,sb);
    uint64_t table_blocks=((uint64_t)ext4_get32(sb,inodes_per_group)*ext4_get16(sb,inode_size)+4095)/4096;
    if(r->data_lba==r->lba[0] || r->data_lba==r->lba[1] || r->data_lba==r->lba[3] ||
       r->data_lba==ext4_bg_get_inode_bitmap(group.block_group,sb) ||
       (r->data_lba>=table && r->data_lba<table+table_blocks) ||
       !r->lba[0] || r->lba[0]==r->lba[1] || r->lba[3]==r->lba[0] || r->lba[3]==r->lba[1]){e=EUCLEAN;goto done;}
    r->inode_offset=(uint32_t)((unsigned char *)inode.inode-inode.block.data);
    r->bg_offset=(uint32_t)((unsigned char *)group.block_group-group.block.data);
    if(r->inode_offset+ext4_get16(sb,inode_size)>4096 || r->bg_offset+ext4_sb_get_desc_size(sb)>4096){e=ENOTSUP;goto done;}
    r->cache[2]=inode.block;inode.block.lb_id=0;r->cache[1]=group.block;group.block.lb_id=0;
    e=ext4_block_get(bd,&r->cache[0],r->lba[0]);if(e)goto done;
    for(unsigned i=0;i<4;i++) {
        e=ext4_blocks_get_direct(bd,r->before[i].bytes,r->lba[i],1);if(e)goto done;
        unsigned ci=i==3?2:i;
        if(i!=2 && (r->cache[ci].buf->refctr!=1 || ext4_bcache_test_flag(r->cache[ci].buf,BC_DIRTY) ||
            memcmp(r->before[i].bytes,r->cache[ci].data,4096))){e=EUCLEAN;goto done;}
        memcpy(r->target[i].bytes,r->before[i].bytes,4096);
    }
    struct ext4_bgroup *bg=(void *)(r->target[1].bytes+r->bg_offset);
    struct ext4_sblock *disk_sb=(void *)(r->before[2].bytes+EXT4_SUPERBLOCK_OFFSET);
    if(!ext4_sb_check(disk_sb) || memcmp(disk_sb->uuid,sb->uuid,sizeof(sb->uuid)) ||
       !alpha_recovery_block_bitmap_valid(sb,bg,r->before[0].bytes) ||
       !ext4_bmap_is_bit_set(r->before[0].bytes,r->bit)){e=EUCLEAN;goto done;}
    uint32_t free_bits=0;
    for(uint32_t i=0;i<group_blocks;i++)if(ext4_bmap_is_bit_clr(r->before[0].bytes,i))free_bits++;
    uint64_t free_total=ext4_sb_get_free_blocks_cnt(sb);
    if(free_bits!=ext4_bg_get_free_blocks_count(bg,sb) || free_total>=ext4_sb_get_blocks_cnt(sb)){e=EUCLEAN;goto done;}
    r->before_sb=*sb;r->target_sb=*sb;
    ext4_bmap_bit_clr(r->target[0].bytes,r->bit);
    ext4_bg_set_free_blocks_count(bg,&r->target_sb,free_bits+1);
    ext4_balloc_set_bitmap_csum(&r->target_sb,bg,r->target[0].bytes);
    alpha_recovery_bg_checksum(&r->target_sb,r->bgid,bg);
    ext4_sb_set_free_blocks_cnt(&r->target_sb,free_total+1);alpha_recovery_sb_checksum(&r->target_sb);
    memcpy(r->target[2].bytes+EXT4_SUPERBLOCK_OFFSET,&r->target_sb,sizeof(r->target_sb));
    struct ext4_inode *target=(void *)(r->target[3].bytes+r->inode_offset);
    target->blocks[count-1]=0;ext4_inode_set_size(target,size-4096);
    ext4_inode_set_blocks_count(&r->target_sb,target,blocks-8);alpha_recovery_inode_checksum(fs,r->inode,target);
    return EOK;
done:
    if(inode.block.lb_id)ext4_fs_put_inode_ref(&inode);
    if(group.block.lb_id)ext4_block_set(bd,&group.block);
    return e;
}
static int alpha_recovery_prepare_next(alpha_mount *m,struct alpha_recovery_record *r) {
    struct ext4_inode_ref inode;struct ext4_fs *fs=&m->mp->fs;
    int e=ext4_fs_get_inode_ref(fs,r->inode,&inode);if(e)return e;
    bool nonempty=ext4_inode_get_size(&fs->sb,inode.inode)!=0;
    e=ext4_fs_put_inode_ref(&inode);if(e)return e;
    if(nonempty && !m->recovery_tail_enabled)return ENOTSUP;
    r->is_tail=nonempty;r->data_lba=0;
    if(!nonempty && r->final_bitmap.lb_id) {
        e=ext4_block_set(fs->bdev,&r->final_bitmap);if(e)return e;
    }
    if(nonempty)return alpha_recovery_prepare_tail(m,r);
    uint32_t per_group=ext4_get32(&fs->sb,inodes_per_group);
    r->bgid=(r->inode-1)/per_group;r->bit=(r->inode-1)%per_group;
    return alpha_recovery_prepare(m,r);
}
static void alpha_recovery_stage(alpha_mount *m,struct alpha_recovery_record *r) {
    r->written_mask=0;r->uncertain_mask=0;r->pending_prepare=false;r->begun=true;
    for(unsigned i=0;i<3;i++) {
        memcpy(r->cache[i].data,r->target[i==2?3:i].bytes,4096);
        ext4_bcache_set_dirty(r->cache[i].buf);
    }
    m->mp->fs.sb=r->target_sb;
}

int alpha_recovery_tick(alpha_mount *m,uint64_t serial) {
    if(alpha_valid(m))return ESTALE;
    struct alpha_recovery_record *r=m->recovery;
    if(!r || !r->active || (!r->begun && !r->pending_prepare) || r->serial!=serial)return ESTALE;
    int e=alpha_recovery_identity(m,r);if(e)return alpha_recovery_fail(m,e);
    struct ext4_blockdev *bd=m->mp->fs.bdev;
    m->recovery_phase=ALPHA_BATCH;
    if(r->pending_prepare) {
        e=alpha_recovery_prepare_next(m,r);
        if(e){alpha_recovery_drop_clean_pins(r,bd);return alpha_recovery_fail(m,e);}
        alpha_recovery_stage(m,r);
    }
    for(unsigned i=0;i<4;i++) {
        if((r->written_mask&(1u<<i)) && !(r->uncertain_mask&(1u<<i)))continue;
        r->uncertain_mask|=1u<<i; /* submitted BEFORE callback: EIO can have changed the disk */
        m->recovery_io_owner=true;
        e=ext4_blocks_set_direct(bd,r->target[i].bytes,r->lba[i],1);
        m->recovery_io_owner=false;
        if(e)return alpha_recovery_fail(m,e);
        r->written_mask|=1u<<i;r->uncertain_mask&=~(1u<<i);
    }
    m->recovery_io_owner=true;e=alpha_recovery_barrier(bd);m->recovery_io_owner=false;
    if(e)return alpha_recovery_fail(m,e);
    m->recovery_phase=ALPHA_VERIFY;
    for(unsigned i=0;i<4;i++) {
        e=ext4_blocks_get_direct(bd,r->verify.bytes,r->lba[i],1);
        if(e)return alpha_recovery_fail(m,e);
        if(memcmp(r->verify.bytes,r->target[i].bytes,4096)) {
            r->uncertain_mask|=1u<<i;
            return alpha_recovery_fail(m,EIO);
        }
    }
    if(memcmp(&m->mp->fs.sb,&r->target_sb,sizeof(r->target_sb)))return alpha_recovery_fail(m,EUCLEAN);
    for(unsigned i=0;i<3;i++) {
        if(r->cache[i].lb_id && (r->cache[i].buf->refctr!=1 || memcmp(r->cache[i].data,r->target[i==2?3:i].bytes,4096)))
            return alpha_recovery_fail(m,EUCLEAN);
    }
    /* Disk readback + flush + inode proof succeeded before retiring cache obligations. */
    for(unsigned i=0;i<3;i++) {
        if(!r->cache[i].lb_id)continue;
        ext4_bcache_remove_dirty_node(bd->bc,r->cache[i].buf);
        ext4_bcache_clear_flag(r->cache[i].buf,BC_DIRTY);
        ext4_bcache_clear_flag(r->cache[i].buf,BC_FLUSH);
        ext4_bcache_set_flag(r->cache[i].buf,BC_UPTODATE);
    }
    e=alpha_recovery_drop_clean_pins(r,bd);if(e)return alpha_recovery_fail(m,e);
    r->completed_batches++;
    if(r->is_tail) {
        ext4_bcache_invalidate_lba(bd->bc,r->data_lba,1);
        r->released_data_blocks++;r->begun=false;r->pending_prepare=true;
        /* Keep mount gate, pin, session, serial, error and quota across safe batches. */
        m->recovery_phase=ALPHA_BATCH;return EAGAIN;
    }
    struct alpha_identity *id=&alpha_ids[r->identity_slot];
    struct alpha_session *session=&alpha_sessions[r->session_slot];
    id->pins=0;id->state=0;session->live=false;
    r->active=false;m->recovery_phase=ALPHA_NORMAL;
    /* Mount's error/sequence remain observable after successful recovery. */
    return EOK;
}
int alpha_reclaim_retry(alpha_mount *m,const alpha_file_key *key) {
    if(alpha_valid(m)||!key)return ESTALE;
    struct alpha_recovery_record *r=m->recovery;
    if(!r || !r->active || key->mount!=r->mount_id || key->inode!=r->inode ||
       key->incarnation!=r->incarnation)return ESTALE;
    return alpha_recovery_tick(m,r->serial);
}
static int alpha_recovery_begin(alpha_mount *m,unsigned session_slot,struct alpha_identity *id) {
    struct ext4_fs *fs=&m->mp->fs;struct ext4_blockdev *bd=fs->bdev;
    if(m->recovery_phase!=ALPHA_NORMAL || m->admitted || m->memory_accesses)return EBUSY;
    if(ext4_sb_get_block_size(&fs->sb)!=4096 || fs->read_only || fs->jbd_journal || fs->curr_trans)return ENOTSUP;
    if(bd->cache_write_back || !alpha_cache_quiet(bd->bc))return EBUSY;
    uint32_t per_group=ext4_get32(&fs->sb,inodes_per_group);
    if(!per_group || per_group>32768 || id->inode<ext4_get32(&fs->sb,first_inode) ||
       id->inode>ext4_get32(&fs->sb,inodes_count))return ENOTSUP;
    if(m->recovery_budget<sizeof(struct alpha_recovery_record))return ENOSPC;
    if(alpha_global_recovery_serial==UINT64_MAX || m->recovery_error_seq==UINT64_MAX)return EOVERFLOW;
    struct alpha_recovery_record *r=&alpha_recovery_records[(unsigned)(m-alpha_mounts)];
    memset(r,0,sizeof(*r));
    r->active=true;r->serial=++alpha_global_recovery_serial;m->recovery_serial=r->serial;r->mount_id=m->id;r->inode=id->inode;r->incarnation=id->incarnation;
    r->identity_slot=(unsigned)(id-alpha_ids);r->session_slot=session_slot;r->session_epoch=alpha_sessions[session_slot].epoch;
    r->bgid=(id->inode-1)/per_group;r->bit=(id->inode-1)%per_group;
    m->recovery=r;m->recovery_phase=ALPHA_BATCH;
    if(m->recovery_peak<sizeof(*r))m->recovery_peak=sizeof(*r);
    int e=alpha_recovery_prepare_next(m,r);
    if(!e && r->is_tail) {
        struct ext4_bgroup *bg=(void *)(r->target[1].bytes+r->bg_offset);
        e=ext4_block_get(bd,&r->final_bitmap,ext4_bg_get_inode_bitmap(bg,&fs->sb));
        if(!e && (r->final_bitmap.buf->refctr!=1 || ext4_bcache_test_flag(r->final_bitmap.buf,BC_DIRTY)))e=EBUSY;
    }
    if(e) {
        if(r->final_bitmap.lb_id)ext4_block_set(bd,&r->final_bitmap);
        alpha_recovery_drop_clean_pins(r,bd);
        r->active=false;
        if(e==EUCLEAN){m->recovery_phase=ALPHA_ISOLATED;m->recovery_error=e;m->recovery_error_seq++;}
        else m->recovery_phase=ALPHA_NORMAL;
        return e; /* no mutation; unexplained pre-existing corruption stays fail-closed, not repaired */
    }
    /* All identity, buffers, absolute targets and isolation ownership exist before mutation. */
    id->state=2;alpha_recovery_stage(m,r);
    return alpha_recovery_tick(m,r->serial);
}

/* Test-only attempts through low-level paths; callable solely while isolated. */
int alpha_recovery_probe_blocked(alpha_mount *m,unsigned kind) {
    if(alpha_valid(m)||m->recovery_phase==ALPHA_NORMAL || !m->recovery || (!m->recovery->begun && !m->recovery->pending_prepare))return EINVAL;
    if(kind==0){uint32_t inode;return ext4_ialloc_alloc_inode(&m->mp->fs,&inode,false);}
    if(kind==1)return ext4_block_cache_flush(m->mp->fs.bdev);
    if(kind==2)return ext4_blocks_set_direct(m->mp->fs.bdev,m->recovery->before[1].bytes,m->recovery->lba[1],1);
    if(kind==3)return ext4_sb_write(m->mp->fs.bdev,&m->mp->fs.sb);
    if(kind==4)return ext4_block_writebytes(m->mp->fs.bdev,m->recovery->lba[1]*4096,m->recovery->before[1].bytes,4096);
    return EINVAL;
}

/* The owner can only write registered immutable full targets, never an old cached image. */
int alpha_recovery_write_guard(struct ext4_fs *fs,const void *bytes,uint64_t lba,uint32_t count) {
    for(unsigned j=0;j<CONFIG_EXT4_MOUNTPOINTS_COUNT;j++) {
        alpha_mount *m=&alpha_mounts[j];
        if(!m->live || &m->mp->fs!=fs || m->recovery_phase==ALPHA_NORMAL)continue;
        struct alpha_recovery_record *r=m->recovery;
        if(!m->recovery_io_owner || !r || !r->active || !r->begun || count!=1)return EBUSY;
        for(unsigned i=0;i<4;i++)if(bytes==r->target[i].bytes && lba==r->lba[i])return EOK;
        return EBUSY;
    }
    return EOK;
}
static struct ext4_inode_ref alpha_test_cache_refs[CONFIG_EXT4_MOUNTPOINTS_COUNT];
int alpha_recovery_test_hold_cache(alpha_mount *m,const alpha_session_token *token) {
    ext4_file file;int e=alpha_file(m,token,&file);if(e)return e;
    struct ext4_inode_ref *ref=&alpha_test_cache_refs[(unsigned)(m-alpha_mounts)];
    if(ref->block.lb_id)return EBUSY;
    return ext4_fs_get_inode_ref(&m->mp->fs,file.inode,ref);
}
int alpha_recovery_test_release_cache(alpha_mount *m) {
    struct ext4_inode_ref *ref=&alpha_test_cache_refs[(unsigned)(m-alpha_mounts)];
    if(!ref->block.lb_id)return ESTALE;
    return ext4_fs_put_inode_ref(ref);
}

int alpha_recovery_cache_miss_guard(struct ext4_fs *fs) {
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++) {
        alpha_mount *m=&alpha_mounts[i];struct alpha_recovery_record *r=m->recovery;
        if(m->live && &m->mp->fs==fs && r && r->active &&
           (r->begun || r->pending_prepare))return ENOSPC;
    }
    return EOK;
}
int alpha_recovery_test_cache_miss(alpha_mount *m) {
    if(alpha_valid(m) || !m->recovery || !m->recovery->active)return EINVAL;
    struct ext4_block block={0};struct ext4_fs *fs=&m->mp->fs;
    int e=ext4_block_get(fs->bdev,&block,ext4_sb_get_blocks_cnt(&fs->sb)-1);
    if(!e)ext4_block_set(fs->bdev,&block);
    return e;
}
int alpha_recovery_test_blocks(alpha_mount *m,const alpha_session_token *token,uint64_t *blocks,unsigned count) {
    ext4_file file;int e=alpha_file(m,token,&file);if(e)return e;
    if(count>12)return EINVAL;
    struct ext4_inode_ref ref;e=ext4_fs_get_inode_ref(&m->mp->fs,file.inode,&ref);if(e)return e;
    for(unsigned i=0;i<count;i++){e=ext4_fs_get_inode_dblk_idx(&ref,i,&blocks[i],false);if(e)break;}
    int put=ext4_fs_put_inode_ref(&ref);return e?e:put;
}

size_t alpha_coordination_bytes(void) {
    return sizeof(alpha_ids)+sizeof(alpha_sessions)+sizeof(alpha_mounts)+sizeof(alpha_recovery_records)+sizeof(alpha_test_cache_refs);
}
_Static_assert(sizeof(alpha_ids)+sizeof(alpha_sessions)+sizeof(alpha_mounts)+sizeof(alpha_recovery_records)+sizeof(alpha_test_cache_refs)<=16u*1024u*1024u,"prototype metadata cap");
