/* Same-run, externally serialized direct-block reclaim; real file-device faults. */
#include "recovery_test_helpers.h"
static void drive(uint64_t serial) {
    for(unsigned steps=0;steps<16;steps++) {
        int e=alpha_recovery_tick(mount,serial);
        if(!e)return;
        assert(e==EAGAIN);
        struct alpha_recovery_view v=status();
        assert(v.active_records==1&&v.used_bytes==v.record_bytes&&v.phase==ALPHA_BATCH);
    }
    assert(!"bounded direct-file reclaim did not terminate");
}
int main(int argc,char **argv) {
    assert(argc==3);setbuf(stdout,NULL);bool reader=!strcmp(argv[2],"reader");
    OK(ext4_device_register(alpha_device(argv[1]),"test"));OK(ext4_mount("test","/",reader));OK(alpha_attach("/",&mount));
    alpha_file_key other_key,key;alpha_session_token other,token;
    if(reader) {
        other=open_file("/other",O_RDONLY,&other_key);token=open_file("/replacement",O_RDONLY,&key);
        check_pattern(&other,8192,19);check_pattern(&token,8197,73);
        OK(alpha_session_release(mount,&other));OK(alpha_session_release(mount,&token));OK(alpha_detach(mount));
        puts("PASS direct_tail_fresh_readonly_process_content_length");return 0;
    }
    other=open_file("/other",O_CREAT|O_RDWR,&other_key);write_pattern(&other,8192,19);
    token=open_file("/doomed",O_CREAT|O_RDWR,&key);OK(alpha_recovery_test_direct_inode(mount,&token));
    unsigned count=!strcmp(argv[2],"limit")?12:3;
    unsigned char data[4096];fill(data,sizeof(data),31);size_t done;
    for(unsigned i=0;i<count;i++){OK(alpha_session_write_at(mount,&token,i*4096,data,sizeof(data),&done));assert(done==4096);}
    uint64_t old_blocks[12];OK(alpha_recovery_test_blocks(mount,&token,old_blocks,count));
    OK(alpha_session_flush(mount,&token));OK(ext4_fremove("/doomed"));
    OK(alpha_recovery_enable_direct_tail(mount));alpha_session_token stale=token;
    bool no_error=false;
    if(!strcmp(argv[2],"budget")) {
        OK(alpha_recovery_set_budget(mount,0));uint64_t writes=alpha_device_writes();
        assert(alpha_session_release(mount,&token)==ENOSPC);assert(alpha_device_writes()==writes);
        uint64_t length;OK(alpha_session_size(mount,&token,&length));assert(length==12288);
        OK(alpha_recovery_set_budget(mount,status().record_bytes));no_error=true;
    } else if(!strcmp(argv[2],"cache_pin")) {
        OK(alpha_recovery_test_hold_cache(mount,&token));uint64_t writes=alpha_device_writes();
        assert(alpha_session_release(mount,&token)==EBUSY);assert(alpha_device_writes()==writes);
        OK(alpha_recovery_test_release_cache(mount));no_error=true;
    } else if(!strcmp(argv[2],"admitted")) {
        OK(alpha_recovery_admit(mount));assert(alpha_session_release(mount,&token)==EBUSY);
        OK(alpha_recovery_leave(mount));no_error=true;
    } else if(!strcmp(argv[2],"limit") || !strcmp(argv[2],"between") || !strcmp(argv[2],"prepare_read"))no_error=true;
    else {
        unsigned kind=ALPHA_FAIL_BEFORE,nth=2;size_t prefix=0;
        if(!strcmp(argv[2],"after"))kind=ALPHA_FAIL_AFTER;
        if(!strcmp(argv[2],"partial")){kind=ALPHA_FAIL_PREFIX;nth=4;prefix=1536;}
        alpha_device_fault(kind,nth,1,prefix);
        interleaved_other=&other;alpha_device_on_write(during_target_write);
    }
    int e;
    if(!strcmp(argv[2],"cancel")) {
        struct initiator task={.token=token};token=(alpha_session_token){UINT64_MAX,0};
        pthread_t thread;assert(!pthread_create(&thread,NULL,initiator_exits,&task));void *ret;
        assert(!pthread_join(thread,&ret));e=(int)(intptr_t)ret;memset(&task,0,sizeof(task));
    } else e=alpha_session_release(mount,&token);
    assert(e==(no_error?EAGAIN:EIO));struct alpha_recovery_view v=status();uint64_t serial=v.serial;
    assert(v.active_records==1);assert(alpha_recovery_test_cache_miss(mount)==ENOSPC);check_gate(&other);report("tail-owned-by-mount");
    if(!strcmp(argv[2],"repeat") || !strcmp(argv[2],"persistent")) {
        unsigned n=!strcmp(argv[2],"persistent")?12:2;alpha_device_fault(ALPHA_FAIL_AFTER,1,n,0);
        unsigned written=v.written_mask;
        for(unsigned i=0;i<n;i++){assert(alpha_recovery_tick(mount,serial)==EIO);v=status();assert(v.written_mask==written&&v.error_seq==1&&v.active_records==1);}
    }
    alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);
    if(!no_error){assert(alpha_recovery_tick(mount,serial)==EAGAIN);v=status();assert(v.completed_batches==1);}
    check_gate(&other);assert(alpha_recovery_set_budget(mount,0)==EBUSY);
    if(!strcmp(argv[2],"between")) {
        token=(alpha_session_token){UINT64_MAX,0}; /* initiator disappears between verified batches */
        assert(status().completed_batches==1);
    } else if(!strcmp(argv[2],"prepare_read")) {
        alpha_device_fault(ALPHA_READ_FAIL,1,1,0);assert(alpha_recovery_tick(mount,serial)==EIO);
        assert(status().completed_batches==1&&status().active_records==1);no_error=false;
        alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);
    } else if(!strcmp(argv[2],"second_batch")) {
        alpha_device_fault(ALPHA_FAIL_AFTER,3,1,0);assert(alpha_recovery_tick(mount,serial)==EIO);
        assert(status().completed_batches==1&&status().error_seq==1);alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);
    }
    drive(serial);v=status();assert(v.phase==ALPHA_NORMAL&&!v.active_records&&!v.used_bytes);
    assert(v.completed_batches==count+1&&v.released_data_blocks==count&&v.error_seq==(no_error?0:1));
    assert(alpha_recovery_tick(mount,serial)==ESTALE);alpha_file_key old;assert(alpha_session_key(mount,&stale,&old)==ESTALE);
    alpha_file_key replacement;alpha_session_token fresh=open_file("/replacement",O_CREAT|O_RDWR,&replacement);
    assert(replacement.inode==key.inode&&replacement.incarnation!=key.incarnation);
    OK(alpha_recovery_test_direct_inode(mount,&fresh));
    write_pattern(&fresh,8197,73);
    uint64_t new_blocks[3];OK(alpha_recovery_test_blocks(mount,&fresh,new_blocks,3));bool reused=false;
    for(unsigned i=0;i<count;i++)for(unsigned j=0;j<3;j++)if(old_blocks[i]==new_blocks[j])reused=true;
    assert(reused);puts("PASS confirmed_data_block_actually_reused_with_new_content");
    check_pattern(&fresh,8197,73);check_pattern(&other,8192,19);
    printf("TAIL case=%s batches=%u released=%llu record=%zu pool=%zu coordination=%zu error_seq=%llu\n",argv[2],v.completed_batches,
        (unsigned long long)v.released_data_blocks,v.record_bytes,v.pool_bytes,v.coordination_bytes,(unsigned long long)v.error_seq);
    OK(alpha_session_release(mount,&fresh));OK(alpha_session_release(mount,&other));OK(alpha_detach(mount));
    puts("PASS bounded_direct_tail_forward_reclaim_then_inode_release");return 0;
}
