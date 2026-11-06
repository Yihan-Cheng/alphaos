/* AlphaOS same-run forward recovery tests on a real disposable ext4 image. */
#include <ext4.h>
#include <ext4_errno.h>
#include <ext4_oflags.h>
#include <ext4_fs.h>
#include "session.h"
#include "device.h"
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static alpha_mount *mount;
#define OK(expr) do { int e=(expr); if(e){fprintf(stderr,"line %d: %s => %d\n",__LINE__,#expr,e);exit(1);} }while(0)
static alpha_session_token open_file(const char *path,int flags,alpha_file_key *key) {
    alpha_reservation reserve;alpha_session_token token;uint32_t intent;
    OK(alpha_reserve(mount,&reserve));OK(alpha_session_open(mount,path,flags,&reserve,&token,key,&intent));return token;
}
static void fill(unsigned char *buf,size_t len,unsigned seed) {
    for(size_t i=0;i<len;i++)buf[i]=(unsigned char)((i*17+seed+(i>>8))&255);
}
static void write_pattern(alpha_session_token *token,size_t size,unsigned seed) {
    unsigned char data[8197];assert(size<=sizeof(data));fill(data,size,seed);size_t done;
    OK(alpha_session_write_at(mount,token,0,data,size,&done));assert(done==size);OK(alpha_session_flush(mount,token));
}
static void check_pattern(alpha_session_token *token,size_t size,unsigned seed) {
    unsigned char expected[8197],actual[8197];fill(expected,size,seed);size_t done;uint64_t length;
    OK(alpha_session_size(mount,token,&length));assert(length==size);
    OK(alpha_session_read_at(mount,token,0,actual,size,&done));assert(done==size&&!memcmp(expected,actual,size));
}
static struct alpha_recovery_view status(void) {
    struct alpha_recovery_view view;OK(alpha_recovery_status(mount,&view));return view;
}
static void report(const char *label) {
    struct alpha_recovery_view v=status();
    printf("STATE label=%s serial=%llu phase=%u confirmed=%u uncertain=%u active=%u used=%zu error=%d error_seq=%llu\n",
        label,(unsigned long long)v.serial,v.phase,v.written_mask,v.uncertain_mask,v.active_records,
        v.used_bytes,v.first_error,(unsigned long long)v.error_seq);
}
static void check_gate(alpha_session_token *other) {
    uint64_t writes=alpha_device_writes();char byte;size_t done;ext4_file file;alpha_reservation r;
    assert(alpha_session_read_at(mount,other,0,&byte,1,&done)==EBUSY);
    assert(alpha_session_write_at(mount,other,99999,"x",1,&done)==EBUSY);
    assert(ext4_fopen2(&file,"/must_not_exist",O_CREAT|O_RDWR)==EBUSY);
    assert(ext4_fremove("/other")==EBUSY);assert(ext4_dir_mk("/must_not_exist_dir")==EBUSY);
    assert(alpha_reserve(mount,&r)==EBUSY);assert(ext4_cache_flush("/")==EBUSY);
    assert(ext4_journal_start("/")==EBUSY);assert(ext4_journal_stop("/")==EBUSY);assert(ext4_recover("/")==EBUSY);
    struct ext4_sblock *sb;assert(ext4_get_sblock("/",&sb)==EBUSY);
    assert(ext4_umount("/")==EBUSY);assert(alpha_recovery_set_budget(mount,0)==EBUSY);
    assert(alpha_recovery_admit(mount)==EBUSY);assert(alpha_recovery_memory_hold(mount)==EBUSY);
    for(unsigned i=0;i<5;i++)assert(alpha_recovery_probe_blocked(mount,i)==EBUSY);
    assert(alpha_device_writes()==writes);
}
static alpha_session_token *interleaved_other;
static unsigned interleaved_attempts;
static void during_target_write(void) {
    assert(status().phase==ALPHA_BATCH);report("during-first-target-write");
    check_gate(interleaved_other);
    interleaved_attempts++;
}
struct initiator { alpha_session_token token; };
static void *initiator_exits(void *arg) {
    struct initiator *work=arg;
    int e=alpha_session_release(mount,&work->token);
    return (void *)(intptr_t)e;
}
