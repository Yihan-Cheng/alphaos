/* AlphaOS session implementation in the same private translation unit as ext4.c. */
static int alpha_valid(alpha_mount *m) {
    return m && m->live && m->mp && m->mp->mounted ? EOK : ESTALE;
}
int alpha_attach(const char *path, alpha_mount **out) {
    struct ext4_mountpoint *mp=ext4_get_mount(path);
    if (!mp || !out) return EINVAL;
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++)
        if(alpha_mounts[i].live && alpha_mounts[i].mp==mp) { *out=&alpha_mounts[i]; return EOK; }
    if(alpha_mount_counter==UINT64_MAX) return EOVERFLOW;
    for(unsigned i=0;i<CONFIG_EXT4_MOUNTPOINTS_COUNT;i++) if(!alpha_mounts[i].live) {
        alpha_mounts[i]=(alpha_mount){.mp=mp,.id=++alpha_mount_counter,.live=true};
        *out=&alpha_mounts[i]; return EOK;
    }
    return ENFILE;
}
int alpha_reserve(alpha_mount *m, alpha_reservation *r) {
    int e=alpha_valid(m); if(e) return e;
    if(alpha_recovery_entry_guard(&m->mp->fs))return EBUSY;
    unsigned s=ALPHA_SESSIONS,id=ALPHA_IDENTITIES;
    if(!r) return EINVAL;
    for(unsigned i=0;i<ALPHA_SESSIONS;i++)
        if(!alpha_sessions[i].live && !alpha_sessions[i].reserved && alpha_sessions[i].epoch<UINT64_MAX){s=i;break;}
    for(unsigned i=0;i<ALPHA_IDENTITIES;i++)
        if(!alpha_ids[i].state && !alpha_ids[i].reserved){id=i;break;}
    if(s==ALPHA_SESSIONS || id==ALPHA_IDENTITIES) return ENFILE;
    alpha_sessions[s].reserved=true; alpha_ids[id].reserved=true;
    *r=(alpha_reservation){.session=s,.identity=id,.valid=true}; return EOK;
}
void alpha_unreserve(alpha_mount *m, alpha_reservation *r) {
    (void)m; if(!r || !r->valid) return;
    alpha_sessions[r->session].reserved=false; alpha_ids[r->identity].reserved=false; r->valid=false;
}
static int alpha_lookup(alpha_mount *m,const alpha_session_token *t,struct alpha_session **s,struct alpha_identity **id) {
    int e=alpha_valid(m); if(e) return e;
    if(alpha_recovery_entry_guard(&m->mp->fs))return EBUSY;
    if(!t || t->slot>=ALPHA_SESSIONS) return ESTALE;
    *s=&alpha_sessions[t->slot];
    if(!(*s)->live || (*s)->mount!=m || (*s)->epoch!=t->epoch) return ESTALE;
    *id=&alpha_ids[(*s)->identity];
    if((*id)->state!=1) return EIO;
    return EOK;
}
static int alpha_publish(alpha_mount *m,alpha_reservation *r,struct alpha_identity *id,int flags,alpha_session_token *t) {
    if(!r || !r->valid || !t || r->session>=ALPHA_SESSIONS || r->identity>=ALPHA_IDENTITIES) return EINVAL;
    if(id->pins==UINT32_MAX) return EOVERFLOW;
    struct alpha_session *s=&alpha_sessions[r->session];
    if(!s->reserved || s->live || s->epoch==UINT64_MAX) return ESTALE;
    s->epoch++; s->mount=m; s->identity=(uint32_t)(id-alpha_ids); s->flags=flags; s->live=true; id->pins++;
    *t=(alpha_session_token){.slot=r->session,.epoch=s->epoch}; alpha_unreserve(m,r); return EOK;
}
int alpha_session_open(alpha_mount *m,const char *path,uint32_t flags,alpha_reservation *r,
    alpha_session_token *t,alpha_file_key *key,uint32_t *trunc) {
    int e=alpha_valid(m); if(e) return e;
    if(!r || !r->valid || !t || !key || !trunc || ext4_get_mount(path)!=m->mp) return EINVAL;
    if(alpha_incarnation==UINT64_MAX) return EOVERFLOW;
    /* Preserve O_EXCL explicitly: this pinned backend does not implement it in generic_open2. */
    ext4_file f;
    if((flags&(O_CREAT|O_EXCL))==(O_CREAT|O_EXCL)) {
        e=ext4_fopen2(&f,path,O_RDONLY);
        if(!e){ext4_fclose(&f);return EEXIST;}
        if(e!=ENOENT) return e;
    }
    e=ext4_fopen2(&f,path,flags&~O_TRUNC); if(e) return e;
    struct alpha_identity *id=alpha_find(&m->mp->fs,f.inode);
    if(id && id->state!=1){ext4_fclose(&f);return EIO;}
    if(!id) {
        id=&alpha_ids[r->identity];
        id->mp=m->mp; id->inode=f.inode; id->pins=0; id->incarnation=++alpha_incarnation; id->state=1;
    }
    ext4_fclose(&f);
    e=alpha_publish(m,r,id,(int)flags,t); if(e) return e;
    *key=(alpha_file_key){m->id,id->inode,id->incarnation}; *trunc=!!(flags&O_TRUNC); return EOK;
}
int alpha_session_clone(alpha_mount *m,const alpha_session_token *from,alpha_reservation *r,alpha_session_token *to) {
    struct alpha_session *s;struct alpha_identity *id;int e=alpha_lookup(m,from,&s,&id);
    return e?e:alpha_publish(m,r,id,s->flags,to);
}
int alpha_session_key(alpha_mount *m,const alpha_session_token *t,alpha_file_key *out) {
    struct alpha_session *s;struct alpha_identity *id;int e=alpha_lookup(m,t,&s,&id);
    if(!e) { *out=(alpha_file_key){m->id,id->inode,id->incarnation}; }
    return e;
}
int alpha_session_size(alpha_mount *m,const alpha_session_token *t,uint64_t *out) {
    struct alpha_session *s;struct alpha_identity *id;int e=alpha_lookup(m,t,&s,&id);if(e)return e;
    struct ext4_inode_ref ref;e=ext4_fs_get_inode_ref(&m->mp->fs,id->inode,&ref);if(e)return e;
    *out=ext4_inode_get_size(&m->mp->fs.sb,ref.inode);return ext4_fs_put_inode_ref(&ref);
}
static int alpha_file(alpha_mount *m,const alpha_session_token *t,ext4_file *f) {
    struct alpha_session *s;struct alpha_identity *id;int e=alpha_lookup(m,t,&s,&id);if(e)return e;
    *f=(ext4_file){.mp=m->mp,.inode=id->inode,.flags=(uint32_t)s->flags,.fpos=0,.fsize=0};return EOK;
}
int alpha_session_read_at(alpha_mount *m,const alpha_session_token *t,uint64_t off,void *buf,size_t size,size_t *done) {
    ext4_file f;*done=0;int e=alpha_file(m,t,&f);if(e)return e;
    uint64_t eof;e=alpha_session_size(m,t,&eof);if(e)return e;
    if(off>=eof)return EOK;
    f.fpos=off;return ext4_fread(&f,buf,size,done);
}
int alpha_session_write_at(alpha_mount *m,const alpha_session_token *t,uint64_t off,const void *buf,size_t size,size_t *done) {
    ext4_file f;*done=0;int e=alpha_file(m,t,&f);if(e)return e;
    if((f.flags&(O_WRONLY|O_RDWR))==O_RDONLY)return EBADF;
    if(size>UINT64_MAX-off)return EOVERFLOW;
    uint64_t eof;e=alpha_session_size(m,t,&eof);if(e)return e;
    /* Extension and holes are routed through explicit zero filling, not stale fpos seek. */
    if(off>eof) { e=alpha_session_resize(m,t,off);if(e)return e; }
    f.fpos=off;return ext4_fwrite(&f,buf,size,done);
}
int alpha_session_resize(alpha_mount *m,const alpha_session_token *t,uint64_t size) {
    ext4_file f;int e=alpha_file(m,t,&f);if(e)return e;
    if((f.flags&(O_WRONLY|O_RDWR))==O_RDONLY)return EBADF;
    uint64_t eof;e=alpha_session_size(m,t,&eof);if(e)return e;
    /* Accepted recovery currently covers empty-inode final release only.
     * Reject unsupported shrink before legacy truncate can detach pointers/free
     * blocks without a mount-owned target record. Equal length is a true no-op. */
    if(m->recovery_enabled && size<=eof)return size==eof?EOK:ENOTSUP;
    if(size<=eof)return ext4_ftruncate(&f,size);
    const unsigned char zero[4096]={0};
    f.fpos=eof;
    while(f.fpos<size){size_t n=(size-f.fpos)>sizeof(zero)?sizeof(zero):(size_t)(size-f.fpos),done=0;
        e=ext4_fwrite(&f,zero,n,&done);if(e)return e;if(done!=n)return EIO;}
    return EOK;
}
int alpha_session_flush(alpha_mount *m,const alpha_session_token *t) {
    struct alpha_session *s;struct alpha_identity *id;int e=alpha_lookup(m,t,&s,&id);
    return e?e:ext4_block_cache_flush(m->mp->fs.bdev);
}
int alpha_session_release(alpha_mount *m,alpha_session_token *t) {
    if(!t || t->slot>=ALPHA_SESSIONS)return ESTALE;
    struct alpha_session *s=&alpha_sessions[t->slot];
    if(alpha_valid(m) || !s->live || s->mount!=m || s->epoch!=t->epoch)return ESTALE;
    struct alpha_identity *id=&alpha_ids[s->identity];
    if(alpha_recovery_entry_guard(&m->mp->fs))return EBUSY;
    if(id->state!=1)return EIO; /* uncertain releases stay retained, never blind free retry */
    if(id->pins==1) {
        struct ext4_inode_ref ref;int e=ext4_fs_get_inode_ref(&m->mp->fs,id->inode,&ref);if(e)return e;
        bool unlinked=ext4_inode_get_links_cnt(ref.inode)==0;
        e=ext4_fs_put_inode_ref(&ref);if(e)return e;
        if(unlinked) {
            if(m->recovery_enabled) {
                e=alpha_recovery_begin(m,(unsigned)t->slot,id);
                if(!e)*t=(alpha_session_token){UINT64_MAX,0};
                return e;
            }
            id->state=2;id->pins=0;
            e=ext4_trunc_inode(m->mp,id->inode,0);
            if(!e){e=ext4_fs_get_inode_ref(&m->mp->fs,id->inode,&ref);
                if(!e){e=ext4_fs_free_inode(&ref);int put=ext4_fs_put_inode_ref(&ref);if(!e)e=put;}}
            if(e){id->state=3;return e;}
        } else id->pins--;
    } else id->pins--;
    s->live=false;*t=(alpha_session_token){UINT64_MAX,0};return EOK;
}
int alpha_mount_can_unmount(alpha_mount *m) {
    int e=alpha_valid(m);if(e)return e;
    for(unsigned i=0;i<ALPHA_SESSIONS;i++)if(alpha_sessions[i].live&&alpha_sessions[i].mount==m)return EBUSY;
    for(unsigned i=0;i<ALPHA_IDENTITIES;i++)if(alpha_ids[i].state && alpha_ids[i].mp==m->mp && alpha_ids[i].state!=1)return EBUSY;
    return EOK;
}
int alpha_detach(alpha_mount *m) {
    int e=alpha_mount_can_unmount(m);if(e)return e;
    e=ext4_umount(m->mp->name);if(e)return e;
    for(unsigned i=0;i<ALPHA_IDENTITIES;i++)if(alpha_ids[i].mp==m->mp)alpha_ids[i].state=0;
    m->live=false;return EOK;
}
int alpha_namespace_replace(alpha_mount *m,const char *from,const char *to) {
    if(alpha_valid(m)||ext4_get_mount(from)!=m->mp||ext4_get_mount(to)!=m->mp)return EINVAL;
    ext4_file f;int e=ext4_fopen2(&f,from,O_RDONLY);if(e)return e;ext4_fclose(&f);
    e=ext4_fopen2(&f,to,O_RDONLY);
    if(!e){ext4_fclose(&f);e=ext4_fremove(to);if(e)return e;}else if(e!=ENOENT)return e;
    return ext4_frename(from,to);
}
void alpha_debug_counters(alpha_mount *m,uint32_t *sb_free,uint32_t *bitmap_free) {
    struct ext4_mount_stats stats;*bitmap_free=0;
    if(alpha_recovery_entry_guard(&m->mp->fs)){*sb_free=UINT32_MAX;*bitmap_free=UINT32_MAX;return;}
    ext4_mount_point_stats(m->mp->name,&stats);*sb_free=stats.free_inodes_count;
    for(uint32_t inode=1;inode<=ext4_get32(&m->mp->fs.sb,inodes_count);inode++) {
        uint32_t bg=((inode-1)/ext4_get32(&m->mp->fs.sb,inodes_per_group));
        struct ext4_block_group_ref ref; if(ext4_fs_get_block_group_ref(&m->mp->fs,bg,&ref))continue;
        struct ext4_block b;int e=ext4_trans_block_get(m->mp->fs.bdev,&b,ext4_bg_get_inode_bitmap(ref.block_group,&m->mp->fs.sb));
        if(!e){if(!ext4_bmap_is_bit_set(b.data,((inode-1)%ext4_get32(&m->mp->fs.sb,inodes_per_group))))(*bitmap_free)++;ext4_block_set(m->mp->fs.bdev,&b);}
        ext4_fs_put_block_group_ref(&ref);
    }
}
