/* Private S4 explicit mounted metadata commit. No unmount or clean-state marking.
 * The synchronous C calls run without yielding on the supported single CPU.
 * Each commit always resubmits shared metadata; no dirty generation is cleared.
 * The mount owner retains pending on ANY error (including uncertain barrier).
 */
extern int alpha_fs_commit(struct ext4_fs *fs);
int alpha_mount_commit(const char *name, int inject) {
 struct ext4_mountpoint *mp=ext4_get_mount(name);
 if(!mp) return ENOENT;
 int e=ext4_block_cache_flush(mp->fs.bdev);
 if(e) return e;
 if(inject) return EIO;
 e=alpha_fs_commit(&mp->fs);
 if(e) return e;
 return ext4_block_cache_flush(mp->fs.bdev);
}
int alpha_mount_observe(const char *name, uint32_t *mem, uint32_t *disk) {
 struct ext4_mountpoint *mp=ext4_get_mount(name);
 if(!mp) return ENOENT;
 unsigned char buf[1024];
 *mem=ext4_get32(&mp->fs.sb,free_inodes_count);
 int e=mp->fs.bdev->bdif->bread(mp->fs.bdev,buf,2,2);
 if(e) return e;
 *disk=ext4_get32((struct ext4_sblock*)buf,free_inodes_count);
 return EOK;
}
/* The fixed file adapter reuses the accepted session/identity implementation.
 * A bounded root owns the session until explicit test teardown; not last-Drop I/O. */
static struct {bool used;alpha_mount *m;alpha_session_token t;alpha_file_key key;} s4_files[4];
int s4_file_open(const char *path, uint64_t *key, unsigned *slot) {
 alpha_mount *m;int e=alpha_attach(path,&m);if(e)return e;
 alpha_reservation r;e=alpha_reserve(m,&r);if(e)return e;
 alpha_session_token t;alpha_file_key k;uint32_t intent;
 e=alpha_session_open(m,path,O_RDWR,&r,&t,&k,&intent);
 if(e){alpha_unreserve(m,&r);return e;}
 for(unsigned i=0;i<4;i++)if(s4_files[i].used&&!memcmp(&k,&s4_files[i].key,sizeof(k))){
  e=alpha_session_release(m,&t);if(e)return e;memcpy(key,&k,sizeof(k));*slot=i;return EOK;
 }
 for(unsigned i=0;i<4;i++)if(!s4_files[i].used){
  s4_files[i].used=true;s4_files[i].m=m;s4_files[i].t=t;s4_files[i].key=k;
  memcpy(key,&k,sizeof(k));*slot=i;return EOK;
 }
 alpha_session_release(m,&t);return ENFILE;
}
int s4_file_io(unsigned slot,int write,uint64_t off,void *buf,size_t len,size_t *done){
 if(slot>=4||!s4_files[slot].used)return ESTALE;
 if(write)return alpha_session_write_at(s4_files[slot].m,&s4_files[slot].t,off,buf,len,done);
 return alpha_session_read_at(s4_files[slot].m,&s4_files[slot].t,off,buf,len,done);
}
int s4_file_raw(unsigned slot,void *buf){
 if(slot>=4||!s4_files[slot].used)return ESTALE;
 struct ext4_fs *fs=&s4_files[slot].m->mp->fs;
 struct ext4_inode_ref ref;ext4_fsblk_t block;
 int e=ext4_fs_get_inode_ref(fs,s4_files[slot].key.inode,&ref);if(e)return e;
 e=ext4_fs_get_inode_dblk_idx(&ref,0,&block,false);int e2=ext4_fs_put_inode_ref(&ref);if(e)return e;if(e2)return e2;
 if(ext4_sb_get_block_size(&fs->sb)!=4096)return ENOTSUP;
 return fs->bdev->bdif->bread(fs->bdev,buf,block*8,8);
}
/* Recovery is not entered in this fixed, linked-file batch. */
int alpha_recovery_barrier(struct ext4_blockdev *bd){(void)bd;return ENOTSUP;}
void alpha_arm_next_device_write(void){/* legacy diagnostic hook not armed */}
