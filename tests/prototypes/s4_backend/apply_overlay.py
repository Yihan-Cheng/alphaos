"""Apply reviewable AlphaOS changes only to a private copied lwext4 tree."""
from pathlib import Path
import difflib
import shutil


def apply(source, overlay, diff_path):
    source, overlay = Path(source), Path(overlay)
    originals={str(p.relative_to(source)):p.read_text() for p in (source/'src').glob('*.c')}
    for name, target in [('session.h','session.h'),('prelude.inc','alpha_prelude.inc'),('session.inc','alpha_session.inc'),('recovery.inc','alpha_recovery.inc')]:
        shutil.copy2(overlay/name, source/'src'/target)
    shutil.copy2(overlay.parent/'s4_interfaces/backend.h', source/'src/alpha_backend.h')
    patches=[]
    def edit(name, changes):
        path=source/name; original=path.read_text(); text=original
        for old,new in changes:
            if text.count(old)!=1: raise RuntimeError(f'{name}: expected one matching patch anchor: {old[:70]!r}')
            text=text.replace(old,new)
        path.write_text(text)
        patches.extend(difflib.unified_diff(original.splitlines(True),text.splitlines(True),fromfile='a/'+name,tofile='b/'+name))
    edit('src/ext4.c',[
        ('static struct ext4_mountpoint s_mp[CONFIG_EXT4_MOUNTPOINTS_COUNT];',
         'static struct ext4_mountpoint s_mp[CONFIG_EXT4_MOUNTPOINTS_COUNT];\n#include "alpha_prelude.inc"'),
        ('\tr = ext4_fs_fini(&mp->fs);','\tr = alpha_guard_unmount(mp);\n\tif (r != EOK) return r;\n\tr = ext4_fs_fini(&mp->fs);'),
        ('\tmp->mounted = 0;','\tmp->mounted = 0;\n\talpha_after_umount(mp);'),
        ('if (ext4_inode_get_links_cnt(child.inode) == 1) {','if (ext4_inode_get_links_cnt(child.inode) == 1 && !alpha_pinned(mp, child.index)) {'),
        ('if (!ext4_inode_get_links_cnt(child.inode)) {','if (!ext4_inode_get_links_cnt(child.inode) && !alpha_pinned(mp, child.index)) {'),
        ('\t\t\t\tif (inode_type != EXT4_INODE_MODE_DIRECTORY)\n\t\t\t\t\tr = ext4_trunc_inode(mp, child.index, 0);',
         '\t\t\t\tif (inode_type != EXT4_INODE_MODE_DIRECTORY) {\n\t\t\t\t\tr = EOK;\n\t\t\t\t\tif(ext4_inode_get_links_cnt(child.inode)==1 && !alpha_pinned(mp,child.index)) r=ext4_trunc_inode(mp,child.index,0);\n\t\t\t\t}'),
        ('\t\t\t\text4_inode_set_del_time(child.inode, -1L);\n\t\t\t\text4_inode_set_links_cnt(child.inode, 0);\n\t\t\t\tchild.dirty = true;\n\n\t\t\t\tr = ext4_fs_free_inode(&child);',
         '\t\t\t\tif(inode_type==EXT4_INODE_MODE_DIRECTORY) ext4_inode_set_links_cnt(child.inode,0);\n\t\t\t\tchild.dirty=true;\n\t\t\t\tr=EOK;\n\t\t\t\tif(!ext4_inode_get_links_cnt(child.inode) && !alpha_pinned(mp,child.index)) {\n\t\t\t\t\text4_inode_set_del_time(child.inode,-1L);\n\t\t\t\t\tr=ext4_fs_free_inode(&child);\n\t\t\t\t}'),
        ('Finish:\n\tr = ext4_fs_put_inode_ref(&ref);\n\n\tif (r != EOK)',
         'Finish:\n\t{ int put=ext4_fs_put_inode_ref(&ref); if(r==EOK) r=put; }\n\n\tif (r != EOK)'),
    ])
    with (source/'src/ext4.c').open('a') as stream: stream.write('\n#include "alpha_session.inc"\n#include "alpha_recovery.inc"\n')
    edit('src/ext4_fs.c',[
        ('#include <ext4_fs.h>','#include <ext4_fs.h>\n#include "session.h"'),
        ('int ext4_fs_free_inode(struct ext4_inode_ref *inode_ref)\n{',
         'int ext4_fs_free_inode(struct ext4_inode_ref *inode_ref)\n{\n\tint guard=alpha_guard_inode_free(inode_ref->fs,inode_ref->index);\n\tif(guard)return guard;'),
        ('\treturn rc;\n}\n\n\n/**@brief Release data block from i-node',
         '\talpha_inode_free_result(fs,inode_ref->index,rc);\n\treturn rc;\n}\n\n\n/**@brief Release data block from i-node'),
    ])
    edit('src/ext4_ialloc.c',[
        ('#include <ext4_ialloc.h>','#include <ext4_ialloc.h>\n#include "session.h"'),
        ('\t/* If released i-node is a directory, decrement used directories count',
         '\t/* Deterministic partial-progress fault: actual bitmap is already cleared. */\n\trc=alpha_after_bitmap_hook(fs,index);\n\tif(rc){ext4_fs_put_block_group_ref(&bg_ref);return rc;}\n\n\t/* If released i-node is a directory, decrement used directories count'),
        ('\t\t\trc = ext4_bmap_bit_find_clr(b.data, 0, inodes_in_bg,\n\t\t\t\t\t\t    &idx_in_bg);',
         '\t\t\tuint32_t search_start=0;\n\t\t\tdo {\n\t\t\t\trc=ext4_bmap_bit_find_clr(b.data,search_start,inodes_in_bg,&idx_in_bg);\n\t\t\t\tif(rc || !alpha_inode_quarantined(fs,ext4_ialloc_bgidx_to_inode(sb,idx_in_bg,bgid)))break;\n\t\t\t\tsearch_start=idx_in_bg+1;\n\t\t\t}while(search_start<inodes_in_bg);\n\t\t\tif(search_start>=inodes_in_bg)rc=ENOSPC;'),
        ('\t\t\t\tcontinue;\n\t\t\t}\n\n\t\t\text4_bmap_bit_set',
         '\t\t\t\tbgid++;\n\t\t\t\tcontinue;\n\t\t\t}\n\n\t\t\text4_bmap_bit_set'),
    ])
    edit('src/ext4_bcache.c',[
        ('int ext4_bcache_free(struct ext4_bcache *bc, struct ext4_block *b)\n{',
         'int ext4_bcache_free(struct ext4_bcache *bc, struct ext4_block *b)\n{\n\tint result=EOK;'),
        ('\t\t\t\text4_block_flush_buf(bc->bdev, buf);',
         '\t\t\t\tresult=ext4_block_flush_buf(bc->bdev, buf);'),
        ('\tb->data = 0;\n\n\treturn EOK;', '\tb->data = 0;\n\n\treturn result;'),
    ])
    # Balance write-back mode on every fwrite exit while preserving the first I/O error.
    text=(source/'src/ext4.c').read_text()
    start=text.index('int ext4_fwrite(');end=text.index('int ext4_fseek(',start)
    old=text[start:end];body=old
    body=body.replace('int r, rr = EOK;', 'int r, rr = EOK;\n\tbool alpha_wb=false;')
    body=body.replace('r = ext4_block_cache_write_back(file->mp->fs.bdev, 1);',
        'r = ext4_block_cache_write_back(file->mp->fs.bdev, 1);\n\tif(r==EOK)alpha_wb=true;')
    body=body.replace('ext4_block_cache_write_back(file->mp->fs.bdev, 0);',
        '{ int wb=ext4_block_cache_write_back(file->mp->fs.bdev,0);alpha_wb=false;if(r==EOK)r=wb; }')
    body=body.replace('Finish:\n',
        'Finish:\n\tif(alpha_wb){int wb=ext4_block_cache_write_back(file->mp->fs.bdev,0);if(r==EOK)r=wb;}\n')
    edit('src/ext4.c',[(old,body)])
    edit('src/ext4_bcache.c',[
        ('#include <ext4_bcache.h>','#include <ext4_bcache.h>\n#include "session.h"'),
        ('\tbuf = ext4_buf_alloc(bc, b->lb_id);','\tif(alpha_recovery_cache_miss_guard(bc->bdev->fs))return ENOSPC;\n\tbuf = ext4_buf_alloc(bc, b->lb_id);'),
    ])
    # Normal mount API admission; the only pointer-returning LOCK caller returns NULL on busy.
    path=source/'src/ext4.c';text=path.read_text();old=text
    import re
    def gate(match):
        expression=match[1]
        result='NULL' if expression=='dir->f.mp' else 'EBUSY'
        return f'if(alpha_recovery_entry_guard(&({expression})->fs))return {result};\n\t'+match[0]
    text=re.sub(r'EXT4_MP_LOCK\(([^)]+)\);',gate,text)
    text=text.replace('#include <ext4.h>', '#include <ext4.h>\n#include "session.h"')
    text=text.replace('*sb = &mp->fs.sb;', 'if(alpha_recovery_entry_guard(&mp->fs))return EBUSY;\n\t*sb = &mp->fs.sb;')
    edit('src/ext4.c',[(old,text)])
    # Pure helpers reuse fixed lwext4 layout/checksum algorithms without lazy initialization.
    extra_fs = r'''
int alpha_recovery_group_ref(struct ext4_fs *fs,uint32_t bgid,struct ext4_block_group_ref *ref) {
    uint32_t block_size=ext4_sb_get_block_size(&fs->sb),desc=ext4_sb_get_desc_size(&fs->sb);
    if(!desc || desc>block_size)return ENOTSUP;
    uint32_t count=block_size/desc;
    uint64_t lba=ext4_fs_get_descriptor_block(&fs->sb,bgid,count);
    int rc=ext4_trans_block_get(fs->bdev,&ref->block,lba);if(rc)return rc;
    ref->block_group=(void *)(ref->block.data+(bgid%count)*desc);
    ref->fs=fs;ref->index=bgid;ref->dirty=false;
    if(!ext4_fs_verify_bg_csum(&fs->sb,bgid,ref->block_group)){
        ext4_block_set(fs->bdev,&ref->block);return EUCLEAN;
    }
    return EOK;
}
void alpha_recovery_bg_checksum(struct ext4_sblock *sb,uint32_t bgid,struct ext4_bgroup *bg) {
    bg->checksum=to_le16(ext4_fs_bg_checksum(sb,bgid,bg));
}
void alpha_recovery_inode_checksum(struct ext4_fs *fs,uint32_t inode,struct ext4_inode *data) {
    struct ext4_inode_ref ref={.fs=fs,.index=inode,.inode=data};
    ext4_fs_set_inode_checksum(&ref);
}
int alpha_recovery_inode_valid(struct ext4_fs *fs,uint32_t inode,struct ext4_inode *data) {
    struct ext4_inode_ref ref={.fs=fs,.index=inode,.inode=data};
    return ext4_fs_verify_inode_csum(&ref);
}
'''
    with (source/'src/ext4_fs.c').open('a') as stream:stream.write(extra_fs)
    edit('src/ext4_super.c',[
        ('#include <ext4_super.h>','#include <ext4_super.h>\n#include "session.h"'),
        ('int ext4_sb_write(struct ext4_blockdev *bdev, struct ext4_sblock *s)\n{',
         'int ext4_sb_write(struct ext4_blockdev *bdev, struct ext4_sblock *s)\n{\n\tif(alpha_recovery_io_guard(bdev->fs))return EBUSY;'),
    ])
    with (source/'src/ext4_super.c').open('a') as stream:
        stream.write('\nvoid alpha_recovery_sb_checksum(struct ext4_sblock *sb){ext4_sb_set_csum(sb); }\n')
    with (source/'src/ext4_balloc.c').open('a') as stream:
        stream.write('\nint alpha_recovery_block_bitmap_valid(struct ext4_sblock *sb,struct ext4_bgroup *bg,void *bitmap){return ext4_balloc_verify_bitmap_csum(sb,bg,bitmap); }\n')
    # Guard low allocator/free and old cached/direct write paths before mutation.
    for name in ['src/ext4_ialloc.c','src/ext4_balloc.c']:
        path=source/name;text=path.read_text();old=text
        if '#include "session.h"' not in text:text=text.replace('#include <ext4_fs.h>','#include <ext4_fs.h>\n#include "session.h"')
        pattern=r'(int ext4_(?:ialloc_(?:alloc|free)_inode|balloc_(?:alloc_block|try_alloc_block|free_block|free_blocks))\([^{}]+\)\n\{)'
        def guard_alloc(match):
            fs='fs' if 'ialloc_' in match[1] else 'inode_ref->fs'
            return match[1]+f'\n\tif(alpha_recovery_entry_guard({fs}))return EBUSY;'
        text=re.sub(pattern,guard_alloc,text)
        edit(name,[(old,text)])
    edit('src/ext4_blockdev.c',[
        ('#include <ext4_blockdev.h>','#include <ext4_blockdev.h>\n#include "session.h"'),
        ('int ext4_block_flush_buf(struct ext4_blockdev *bdev, struct ext4_buf *buf)\n{',
         'int ext4_block_flush_buf(struct ext4_blockdev *bdev, struct ext4_buf *buf)\n{\n\tif(alpha_recovery_io_guard(bdev->fs))return EBUSY;'),
        ('int ext4_block_cache_flush(struct ext4_blockdev *bdev)\n{',
         'int ext4_block_cache_flush(struct ext4_blockdev *bdev)\n{\n\tif(alpha_recovery_io_guard(bdev->fs))return EBUSY;'),
    ])
    path=source/'src/ext4_blockdev.c';text=path.read_text();old=text
    text=re.sub(r'(int ext4_blocks_set_direct\([^{}]+\)\n\{)',
        r'\1\n\tif(alpha_recovery_write_guard(bdev->fs,buf,lba,cnt))return EBUSY;',text)
    edit('src/ext4_blockdev.c',[(old,text)])
    path=source/'src/ext4_blockdev.c';text=path.read_text();old=text
    text=re.sub(r'(int ext4_block_writebytes\([^{}]+\)\n\{)',
        r'\1\n\tif(alpha_recovery_io_guard(bdev->fs))return EBUSY;',text)
    edit('src/ext4_blockdev.c',[(old,text)])
    # Journal lifecycle is outside this prototype's selected mode; it cannot bypass isolation.
    path=source/'src/ext4.c';text=path.read_text();old=text
    for function in ['ext4_journal_start','ext4_journal_stop','ext4_recover']:
        pattern=r'(int '+function+r'\([^{}]+\)\n\{)'
        text=re.sub(pattern,r'\1\n\tstruct ext4_mountpoint *alpha_mp=ext4_get_mount(mount_point);\n\tif(alpha_mp && alpha_recovery_entry_guard(&alpha_mp->fs))return EBUSY;',text)
    edit('src/ext4.c',[(old,text)])
    with (source/'src/ext4_ialloc.c').open('a') as stream:
        stream.write('\nint alpha_recovery_bitmap_valid(struct ext4_sblock *sb,struct ext4_bgroup *bg,void *data){return ext4_ialloc_verify_bitmap_csum(sb,bg,data); }\n')
    # Emit one complete original-to-final diff, including pure helper additions and overlay files.
    # The helpers derive from fixed ext4_fs.c/ext4_super.c; their original notices remain intact.
    complete=[]
    for name,original in sorted(originals.items()):
        modified=(source/name).read_text()
        if original!=modified:complete.extend(difflib.unified_diff(original.splitlines(True),modified.splitlines(True),fromfile='a/'+name,tofile='b/'+name))
    for name in ['alpha_backend.h','session.h','alpha_prelude.inc','alpha_session.inc','alpha_recovery.inc']:
        complete.extend(difflib.unified_diff([], (source/'src'/name).read_text().splitlines(True),fromfile='/dev/null',tofile='b/src/'+name))
    Path(diff_path).write_text(''.join(complete))
