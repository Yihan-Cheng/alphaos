/* Diagnostic only: ordinary mount and raw counter observation, no repair. */
#include <ext4_bitmap.h>
struct diag_view { uint32_t mem_sb,disk_sb,raw_bg,bitmap_free; };
static struct ext4_mountpoint *dm;
static unsigned char dbuf[4096];
int diag_mount(struct ext4_blockdev *bd){int e=ext4_device_register(bd,"diag");if(e)return e;e=ext4_mount("diag","diag/",false);if(!e)dm=ext4_get_mount("diag/");return e;}
int diag_view(struct diag_view *v){
 struct ext4_blockdev *bd=dm->fs.bdev;v->mem_sb=ext4_get32(&dm->fs.sb,free_inodes_count);
 int e=bd->bdif->bread(bd,dbuf,0,8);if(e)return e;
 v->disk_sb=ext4_get32((struct ext4_sblock*)(dbuf+1024),free_inodes_count);
 e=bd->bdif->bread(bd,dbuf,8,8);if(e)return e;
 v->raw_bg=ext4_bg_get_free_inodes_count((void*)dbuf,&dm->fs.sb);
 uint64_t bitmap=ext4_bg_get_inode_bitmap((void*)dbuf,&dm->fs.sb);
 e=bd->bdif->bread(bd,dbuf,bitmap*8,8);if(e)return e;v->bitmap_free=0;
 if(ext4_get32(&dm->fs.sb,inodes_count)>32768)return EIO;
 for(uint32_t i=0;i<ext4_get32(&dm->fs.sb,inodes_count);i++)if(ext4_bmap_is_bit_clr(dbuf,i))v->bitmap_free++;
 return 0;
}
int diag_unmount(void){int e=ext4_umount("diag/");if(e)return e;return ext4_device_unregister("diag");}
