/* AlphaOS test-only kernel fixture in private ext4.c. No repair tool is used. */
#include <ext4_crc32.h>
struct alpha_kernel_view {
    uint32_t phase,written,uncertain,active;
    int32_t error;
    uint32_t inode,pins,identity_state,mem_sb,disk_sb,disk_bg,bitmap_free,inode_used,mem_bg;
    uint64_t serial,error_seq,bitmap_lba,group_lba;
};
static alpha_mount *km;
static alpha_session_token kt,kold;
static alpha_file_key kk;
static uint64_t kbitmap,kgroup;
static unsigned kbit,kgroup_offset;
static unsigned char kscratch[4096];
#define K(call) do{int ke=(call);if(ke)return (int)(__LINE__*1000+ke);}while(0)
int alpha_kernel_setup(struct ext4_blockdev *bd) {
    K(ext4_device_register(bd,"probe"));K(ext4_mount("probe","probe/",false));K(alpha_attach("probe/",&km));
    alpha_reservation reservation;uint32_t intent;
    K(alpha_reserve(km,&reservation));K(alpha_session_open(km,"probe/doomed",O_CREAT|O_RDWR,&reservation,&kt,&kk,&intent));
    kold=kt;struct ext4_inode_ref inode;struct ext4_block_group_ref group;
    K(ext4_fs_get_inode_ref(&km->mp->fs,(uint32_t)kk.inode,&inode));
    uint32_t per=ext4_get32(&km->mp->fs.sb,inodes_per_group);
    K(alpha_recovery_group_ref(&km->mp->fs,((uint32_t)kk.inode-1)/per,&group));
    kbitmap=ext4_bg_get_inode_bitmap(group.block_group,&km->mp->fs.sb);kgroup=group.block.lb_id;
    kbit=((uint32_t)kk.inode-1)%per;kgroup_offset=(unsigned)((unsigned char*)group.block_group-group.block.data);
    K(ext4_fs_put_inode_ref(&inode));K(ext4_block_set(bd,&group.block));
    K(alpha_session_flush(km,&kt));K(ext4_fremove("probe/doomed"));
    K(ext4_block_cache_flush(bd));K(ext4_sb_write(bd,&km->mp->fs.sb));
    K(alpha_recovery_enable(km));return 0;
}
int alpha_kernel_release(void){return alpha_session_release(km,&kt);}
int alpha_kernel_tick(void){return alpha_recovery_tick(km,km->recovery_serial);}
int alpha_kernel_view(struct alpha_kernel_view *v) {
    struct ext4_blockdev *bd=km->mp->fs.bdev;
    memset(v,0,sizeof(*v));v->phase=km->recovery_phase;v->error=km->recovery_error;v->serial=km->recovery_serial;v->error_seq=km->recovery_error_seq;
    v->inode=(uint32_t)kk.inode;v->mem_sb=ext4_get32(&km->mp->fs.sb,free_inodes_count);v->bitmap_lba=kbitmap;v->group_lba=kgroup;
    struct alpha_identity *identity=alpha_find(&km->mp->fs,(uint32_t)kk.inode);
    if(identity){v->pins=identity->pins;v->identity_state=identity->state;}
    struct alpha_recovery_record *r=km->recovery;
    if(r){v->active=r->active;v->written=r->written_mask;v->uncertain=r->uncertain_mask;}
    /* Independent raw physical reads, not two fields in the same cached view. */
    K(bd->bdif->bread(bd,kscratch,kbitmap*8,8));
    uint32_t count=ext4_get32(&km->mp->fs.sb,inodes_count);
    for(uint32_t i=0;i<count;i++)if(ext4_bmap_is_bit_clr(kscratch,i))v->bitmap_free++;
    v->inode_used=ext4_bmap_is_bit_set(kscratch,kbit)!=0;
    K(bd->bdif->bread(bd,kscratch,kgroup*8,8));
    v->disk_bg=ext4_bg_get_free_inodes_count((void*)(kscratch+kgroup_offset),&km->mp->fs.sb);
    if(r && r->cache[1].lb_id)v->mem_bg=ext4_bg_get_free_inodes_count((void*)(r->cache[1].data+kgroup_offset),&km->mp->fs.sb);
    else v->mem_bg=v->disk_bg;
    K(bd->bdif->bread(bd,kscratch,0,8));v->disk_sb=ext4_get32((struct ext4_sblock*)(kscratch+EXT4_SUPERBLOCK_OFFSET),free_inodes_count);
    return 0;
}
int alpha_kernel_raw_hashes(uint32_t *out) {
    struct ext4_blockdev *bd=km->mp->fs.bdev;uint64_t blocks[3]={kbitmap,kgroup,0};
    for(unsigned i=0;i<3;i++){K(bd->bdif->bread(bd,kscratch,blocks[i]*8,8));out[i]=ext4_crc32c(EXT4_CRC32_INIT,kscratch,4096);}
    return 0;
}
int alpha_kernel_gate(void) {
    alpha_reservation reservation;ext4_file file;
    if(alpha_reserve(km,&reservation)!=EBUSY || ext4_fopen2(&file,"probe/forbidden",O_CREAT|O_RDWR)!=EBUSY || ext4_fremove("probe/other")!=EBUSY)return EINVAL;
    for(unsigned i=0;i<5;i++)if(alpha_recovery_probe_blocked(km,i)!=EBUSY)return EINVAL;
    return 0;
}
int alpha_kernel_finish(unsigned noflush) {
    if(noflush){
        /* Only after rejection was proved: ordinary legacy fixture teardown.
         * Not a successful no-FLUSH recovery and outside the measured reclaim window. */
        if(km->recovery_phase!=ALPHA_NORMAL || km->recovery->active)return EBUSY;
        km->recovery_enabled=false;K(alpha_session_release(km,&kt));
    }else{
        if(km->recovery_phase!=ALPHA_NORMAL || km->recovery->active)return EBUSY;
        alpha_file_key oldkey;if(alpha_session_key(km,&kold,&oldkey)!=ESTALE)return EINVAL;
    }
    alpha_reservation reserve;alpha_session_token token;alpha_file_key key;uint32_t intent;
    K(alpha_reserve(km,&reserve));K(alpha_session_open(km,"probe/replacement",O_CREAT|O_RDWR,&reserve,&token,&key,&intent));
    if(key.inode!=kk.inode || key.incarnation==kk.incarnation)return EINVAL;
    unsigned char data[512],read[512];for(unsigned i=0;i<sizeof(data);i++)data[i]=(unsigned char)(i*17+91);
    size_t done;K(alpha_session_write_at(km,&token,0,data,sizeof(data),&done));if(done!=sizeof(data))return EIO;
    K(alpha_session_read_at(km,&token,0,read,sizeof(read),&done));if(done!=sizeof(data)||memcmp(data,read,sizeof(data)))return EIO;
    if(!noflush){size_t n;if(alpha_session_write_at(km,&kold,0,"x",1,&n)!=ESTALE)return EINVAL;}
    K(alpha_session_flush(km,&token));K(alpha_session_release(km,&token));K(alpha_detach(km));K(ext4_device_unregister("probe"));return 0;
}
