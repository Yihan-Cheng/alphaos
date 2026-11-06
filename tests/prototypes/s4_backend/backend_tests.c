/* AlphaOS host tests against actual lwext4 + private session patch; not kernel gate evidence. */
#include <ext4.h>
#include <ext4_errno.h>
#include <ext4_oflags.h>
#include <ext4_fs.h>
#include "session.h"
#include "device.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <errno.h>
static alpha_mount *mount;
#define OK(e) do{int result=(e);if(result){fprintf(stderr,"%s:%d: %s => %d\n",__FILE__,__LINE__,#e,result);exit(1);}}while(0)
static alpha_session_token open_session(const char *path,int flags,alpha_file_key *key) {
    alpha_reservation r;alpha_session_token token;uint32_t trunc;
    OK(alpha_reserve(mount,&r));int e=alpha_session_open(mount,path,(uint32_t)flags,&r,&token,key,&trunc);
    if(e){alpha_unreserve(mount,&r);fprintf(stderr,"open %s errno=%d\n",path,e);exit(1);}return token;
}
static void write_session(alpha_session_token *t,const char *bytes,size_t n){size_t done;OK(alpha_session_write_at(mount,t,0,bytes,n,&done));assert(done==n);}
static void expect(alpha_session_token *t,const char *bytes,size_t n){char buffer[64]={0};size_t done;assert(n<=sizeof(buffer));OK(alpha_session_read_at(mount,t,0,buffer,n,&done));assert(done==n&&!memcmp(bytes,buffer,n));}
static void release(alpha_session_token *t){OK(alpha_session_release(mount,t));}
static void basic(void) {
    alpha_file_key a,b,c;alpha_session_token one=open_session("/a",O_CREAT|O_RDWR,&a);
    write_session(&one,"alpha",5);OK(ext4_flink("/a","/hard"));
    alpha_session_token two=open_session("/hard",O_RDWR,&b);assert(!memcmp(&a,&b,sizeof(a)));
    OK(ext4_frename("/a","/renamed"));
    alpha_session_token three=open_session("/renamed",O_RDWR,&c);assert(!memcmp(&a,&c,sizeof(a)));
    write_session(&two,"shared",6);expect(&one,"shared",6);expect(&three,"shared",6);
    assert(alpha_mount_can_unmount(mount)==EBUSY);assert(ext4_umount("/")==EBUSY);
    release(&two);release(&three);expect(&one,"shared",6);release(&one);
    puts("PASS identity_open_hardlink_rename_clone_visibility_unmount");
}
static void unlink_reuse(void) {
    alpha_file_key oldkey,newkey,reused;alpha_session_token old=open_session("/old",O_CREAT|O_RDWR,&oldkey);
    write_session(&old,"original",8);alpha_session_token stale=old;
    OK(ext4_fremove("/old"));expect(&old,"original",8);write_session(&old,"retained",8);OK(alpha_session_flush(mount,&old));
    alpha_session_token newer=open_session("/old",O_CREAT|O_RDWR,&newkey);assert(newkey.inode!=oldkey.inode);
    write_session(&newer,"new",3);expect(&old,"retained",8);
    release(&old);size_t done;char buf[10];assert(alpha_session_read_at(mount,&stale,0,buf,sizeof(buf),&done)==ESTALE);
    bool seen=false;char path[32];
    for(unsigned i=0;i<64;i++) {
        snprintf(path,sizeof(path),"/reuse%u",i);alpha_session_token t=open_session(path,O_CREAT|O_RDWR,&reused);
        if(reused.inode==oldkey.inode){assert(reused.incarnation!=oldkey.incarnation);seen=true;release(&t);break;}
        release(&t);
    }
    assert(seen);expect(&newer,"new",3);release(&newer);
    puts("PASS unlink_same_name_real_inode_reuse_and_stale_token");
}
static void clone_and_trunc(void) {
    alpha_file_key key;alpha_session_token one=open_session("/clone",O_CREAT|O_RDWR,&key),two;
    write_session(&one,"keep",4);alpha_reservation r;OK(alpha_reserve(mount,&r));OK(alpha_session_clone(mount,&one,&r,&two));
    OK(ext4_fremove("/clone"));release(&one);expect(&two,"keep",4);release(&two);
    one=open_session("/resize",O_CREAT|O_RDWR,&key);write_session(&one,"abcdefgh",8);
    OK(alpha_reserve(mount,&r));uint32_t intent;alpha_file_key key2;
    OK(alpha_session_open(mount,"/resize",O_RDWR|O_TRUNC,&r,&two,&key2,&intent));assert(intent==1);
    expect(&one,"abcdefgh",8);OK(alpha_session_resize(mount,&two,3));expect(&one,"abc",3);
    OK(alpha_session_resize(mount,&two,8197));uint64_t size;OK(alpha_session_size(mount,&one,&size));assert(size==8197);
    char zero[64];size_t done;memset(zero,0xff,sizeof(zero));OK(alpha_session_read_at(mount,&one,8133,zero,sizeof(zero),&done));
    assert(done==64);for(unsigned i=0;i<64;i++)assert(zero[i]==0);
    release(&one);release(&two);
    one=open_session("/resize",O_RDONLY,&key);assert(alpha_session_resize(mount,&one,8198)==EBADF);
    assert(alpha_session_write_at(mount,&one,10000,"x",1,&done)==EBADF);OK(alpha_session_size(mount,&one,&size));assert(size==8197);
    release(&one);puts("PASS clone_release_order_trunc_intent_resize_zero_fill_readonly");
}
static void rename_and_directory(void) {
    alpha_file_key a,b;alpha_session_token source=open_session("/src",O_CREAT|O_RDWR,&a);
    alpha_session_token target=open_session("/dst",O_CREAT|O_RDWR,&b);
    write_session(&source,"source",6);write_session(&target,"target",6);
    OK(alpha_namespace_replace(mount,"/src","/dst"));expect(&source,"source",6);expect(&target,"target",6);
    alpha_file_key k;alpha_session_token current=open_session("/dst",O_RDWR,&k);assert(k.incarnation==a.incarnation);
    release(&source);release(&target);release(&current);
    OK(ext4_dir_mk("/tree"));alpha_session_token child=open_session("/tree/child",O_CREAT|O_RDWR,&k);write_session(&child,"child",5);
    OK(ext4_flink("/tree/child","/outside"));OK(ext4_dir_rm("/tree"));expect(&child,"child",5);
    alpha_session_token outside=open_session("/outside",O_RDWR,&a);assert(a.incarnation==k.incarnation);
    expect(&outside,"child",5);release(&child);release(&outside);
    puts("PASS rename_replace_open_target_and_recursive_dir_hardlink");
}
static void write_error(void) {
    alpha_file_key k;alpha_session_token t=open_session("/fault",O_CREAT|O_RDWR,&k);
    char buffer[8192];memset(buffer,'A',sizeof(buffer));size_t done;
    OK(alpha_session_write_at(mount,&t,0,buffer,sizeof(buffer),&done));OK(alpha_session_flush(mount,&t));
    alpha_arm_next_device_write();int e=alpha_session_write_at(mount,&t,0,buffer,sizeof(buffer),&done);
    printf("WRITE_ERROR errno=%d done=%zu callback_errors=%u\n",e,done,alpha_device_errors());
    assert(e==EIO && done<sizeof(buffer));
    memset(buffer,'R',sizeof(buffer));OK(alpha_session_write_at(mount,&t,0,buffer,sizeof(buffer),&done));assert(done==sizeof(buffer));
    OK(alpha_session_flush(mount,&t));char readback[8192];OK(alpha_session_read_at(mount,&t,0,readback,sizeof(readback),&done));
    assert(done==sizeof(readback)&&!memcmp(buffer,readback,sizeof(buffer)));release(&t);
    puts("PASS direct_device_write_error_not_overwritten_by_cleanup");
}
static void reclaim_error(void) {
    alpha_file_key key;alpha_session_token t=open_session("/doomed",O_CREAT|O_RDWR,&key);
    OK(ext4_fremove("/doomed"));uint32_t sb0,bm0,sb1,bm1;alpha_debug_counters(mount,&sb0,&bm0);assert(sb0==bm0);
    alpha_fail_after_bitmap_once();int e=alpha_session_release(mount,&t);
    alpha_debug_counters(mount,&sb1,&bm1);
    printf("RECLAIM_PARTIAL errno=%d sb_before=%u bitmap_before=%u sb_after=%u bitmap_after=%u device_errors=%u\n",e,sb0,bm0,sb1,bm1,alpha_device_errors());
    assert(e==EIO && alpha_device_errors()>0 && sb1!=bm1);
    assert(alpha_mount_can_unmount(mount)==EBUSY);
    alpha_file_key another;alpha_session_token x=open_session("/after_error",O_CREAT|O_RDWR,&another);
    assert(another.inode!=key.inode);release(&x);
    puts("BLOCKER allocator_inode_quarantine_prevents_reuse_but_shared_counters_need_repair recovery=DISABLED_LEGACY_NEGATIVE_CONTROL");
    puts("DIAGNOSTIC_CONFIRMED partial_bitmap_failure_requires_recovery_protocol");
}
int main(int argc,char **argv) {
    setbuf(stdout,NULL);assert(argc==3);OK(ext4_device_register(alpha_device(argv[1]),"test"));OK(ext4_mount("test","/",false));OK(alpha_attach("/",&mount));
    if(!strcmp(argv[2],"normal")){basic();unlink_reuse();clone_and_trunc();rename_and_directory();OK(alpha_detach(mount));puts("PASS normal_sessions");}
    else if(!strcmp(argv[2],"write_error")){write_error();}
    else if(!strcmp(argv[2],"reclaim_error")){reclaim_error();}
    else return 2;
    return 0;
}
