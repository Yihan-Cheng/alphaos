#include "recovery_test_helpers.h"
int main(int argc,char **argv) {
    assert(argc==3);setbuf(stdout,NULL);
    bool reader=!strcmp(argv[2],"reader");
    OK(ext4_device_register(alpha_device(argv[1]),"test"));OK(ext4_mount("test","/",reader));OK(alpha_attach("/",&mount));
    alpha_file_key other_key,key;alpha_session_token other,token;
    if(reader) {
        other=open_file("/other",O_RDONLY,&other_key);token=open_file("/replacement",O_RDONLY,&key);
        assert(other_key.inode!=key.inode);check_pattern(&other,8192,19);check_pattern(&token,8197,73);
        OK(alpha_session_release(mount,&other));OK(alpha_session_release(mount,&token));OK(alpha_detach(mount));
        puts("PASS fresh_readonly_process_content_length_and_distinct_objects");return 0;
    }
    other=open_file("/other",O_CREAT|O_RDWR,&other_key);write_pattern(&other,8192,19);
    token=open_file("/doomed",O_CREAT|O_RDWR,&key);alpha_session_token stale=token;
    OK(ext4_fremove("/doomed"));OK(alpha_recovery_enable(mount));
    uint32_t free_before,bits_before;alpha_debug_counters(mount,&free_before,&bits_before);assert(free_before==bits_before);
    struct alpha_recovery_view view=status();assert(view.record_bytes<=40*1024&&view.pool_bytes<=80*1024&&view.coordination_bytes<=16*1024*1024);
    bool no_error=false;
    if(!strcmp(argv[2],"unsupported_resize")) {
        uint64_t writes=alpha_device_writes();
        assert(alpha_session_resize(mount,&other,4096)==ENOTSUP);
        assert(alpha_session_resize(mount,&other,0)==ENOTSUP);
        OK(alpha_session_resize(mount,&other,8192));
        assert(alpha_device_writes()==writes);
        check_pattern(&other,8192,19);
        assert(status().phase==ALPHA_NORMAL&&!status().active_records);
        OK(alpha_session_release(mount,&token));no_error=true;
        puts("PASS unsupported_shrink_rejected_before_mutation_equal_size_noop");
    } else if(!strcmp(argv[2],"budget")) {
        OK(alpha_recovery_set_budget(mount,0));uint64_t writes=alpha_device_writes();
        assert(alpha_session_release(mount,&token)==ENOSPC);assert(alpha_device_writes()==writes);
        report("verified-and-reopened");
    view=status();assert(view.phase==ALPHA_NORMAL&&!view.active_records&&!view.used_bytes);
        uint32_t a,b;alpha_debug_counters(mount,&a,&b);assert(a==free_before&&b==bits_before);
        alpha_file_key still;OK(alpha_session_key(mount,&token,&still));assert(!memcmp(&still,&key,sizeof(key)));
        OK(alpha_recovery_set_budget(mount,view.record_bytes));OK(alpha_session_release(mount,&token));no_error=true;
        puts("PASS budget_rejects_before_mutation_and_preserves_session");
    } else if(!strcmp(argv[2],"cache_pin")) {
        uint64_t writes=alpha_device_writes();OK(alpha_recovery_test_hold_cache(mount,&other));
        assert(alpha_session_release(mount,&token)==EBUSY);assert(alpha_device_writes()==writes);
        assert(status().active_records==0);OK(alpha_recovery_test_release_cache(mount));
        OK(alpha_session_release(mount,&token));no_error=true;
        puts("PASS real_old_cache_reference_drains_before_target_capture");
    } else if(!strcmp(argv[2],"admitted")) {
        uint64_t writes=alpha_device_writes();OK(alpha_recovery_admit(mount));
        assert(alpha_session_release(mount,&token)==EBUSY);assert(alpha_device_writes()==writes);
        /* The admitted operation is allowed to finish before any destructive batch starts. */
        check_pattern(&other,8192,19);OK(alpha_recovery_leave(mount));assert(alpha_recovery_leave(mount)==EINVAL);
        OK(alpha_recovery_memory_hold(mount));assert(alpha_session_release(mount,&token)==EBUSY);
        assert(alpha_device_writes()==writes);OK(alpha_recovery_memory_leave(mount));
        assert(alpha_recovery_memory_leave(mount)==EINVAL);OK(alpha_session_release(mount,&token));no_error=true;
        puts("PASS preexisting_admission_and_memory_access_drain_before_batch");
    } else {
        unsigned kind=ALPHA_FAIL_BEFORE,nth=2;size_t prefix=0;
        if(!strcmp(argv[2],"after"))kind=ALPHA_FAIL_AFTER;
        if(!strcmp(argv[2],"inode_after")){kind=ALPHA_FAIL_AFTER;nth=4;}
        if(!strcmp(argv[2],"partial")){kind=ALPHA_FAIL_PREFIX;nth=3;prefix=1536;}
        alpha_device_fault(kind,nth,1,prefix);
        interleaved_other=&other;alpha_device_on_write(during_target_write);
        if(!strcmp(argv[2],"cancel")) {
            struct initiator task={.token=token};token=(alpha_session_token){UINT64_MAX,0};
            pthread_t thread;assert(!pthread_create(&thread,NULL,initiator_exits,&task));
            void *result;assert(!pthread_join(thread,&result));assert((intptr_t)result==EIO);
            memset(&task,0,sizeof(task)); /* no initiating context or session handle drives recovery */
            puts("PASS initiating_host_thread_exits_mount_retains_operation");
        } else assert(alpha_session_release(mount,&token)==EIO);
        assert(interleaved_attempts==1);
        if(kind==ALPHA_FAIL_AFTER)assert(alpha_device_failed_bytes()==4096);
        if(kind==ALPHA_FAIL_PREFIX)assert(alpha_device_failed_bytes()==1536);
        report("after-initial-EIO");
        printf("FAULT mode=%u failed_bytes=%zu callback_errors=%u\n",kind,alpha_device_failed_bytes(),alpha_device_errors());
        view=status();unsigned confirmed=(1u<<(nth-1))-1;
        assert(view.phase==ALPHA_ISOLATED&&view.active_records==1&&view.used_bytes==view.record_bytes);
        assert(view.written_mask==confirmed&&view.first_error==EIO&&view.error_seq==1);
        assert(view.isolated_inodes==1&&view.isolated_metadata==4);
        check_gate(&other);
        alpha_file_key wrong=key;wrong.incarnation++;
        assert(alpha_reclaim_retry(mount,&wrong)==ESTALE);
        uint64_t serial=view.serial;size_t retained=view.used_bytes;
        if(!strcmp(argv[2],"repeat") || !strcmp(argv[2],"persistent")) {
            unsigned count=!strcmp(argv[2],"persistent")?12:2;
            alpha_device_fault(ALPHA_FAIL_BEFORE,1,count,0);
            for(unsigned i=0;i<count;i++) {
                assert(alpha_recovery_tick(mount,serial)==EIO);report("retry-EIO");view=status();
                assert(view.written_mask==confirmed&&view.used_bytes==retained&&view.active_records==1&&view.error_seq==1);
            }
            puts("PASS repeated_failures_keep_confirmed_progress_and_bounded_record");
        } else if(!strcmp(argv[2],"flush_before") || !strcmp(argv[2],"flush_after")) {
            alpha_device_fault(!strcmp(argv[2],"flush_before")?ALPHA_FLUSH_BEFORE:ALPHA_FLUSH_AFTER,1,1,0);
            assert(alpha_recovery_tick(mount,serial)==EIO);report("retry-EIO");view=status();assert(view.written_mask==15&&view.active_records==1);
            uint64_t writes=alpha_device_writes();alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);
            OK(alpha_recovery_tick(mount,serial));assert(alpha_device_writes()==writes);
            puts("PASS barrier_failure_retains_record_without_rewriting_confirmed_blocks");
        } else if(!strcmp(argv[2],"verify_read")) {
            alpha_device_fault(ALPHA_READ_FAIL,1,1,0);assert(alpha_recovery_tick(mount,serial)==EIO);
            view=status();assert(view.written_mask==15&&view.phase==ALPHA_ISOLATED&&view.active_records==1);
            puts("PASS readback_error_keeps_isolation_until_independent_readback_succeeds");
        }
        view=status();
        if(view.active_records){alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);OK(alpha_recovery_tick(mount,serial));}
        assert(alpha_recovery_tick(mount,serial)==ESTALE);
        puts("PASS original_EIO_case_forward_recovery_without_repeating_free");
    }
    report("verified-and-reopened");
    view=status();assert(view.phase==ALPHA_NORMAL&&!view.active_records&&!view.used_bytes&&view.written_mask==15);
    assert(view.first_error==(no_error?0:EIO));assert(view.error_seq==(no_error?0:1));
    struct alpha_recovery_view again=status();assert(again.error_seq==view.error_seq&&again.first_error==view.first_error);
    uint32_t free_after,bits_after;alpha_debug_counters(mount,&free_after,&bits_after);
    assert(free_after==free_before+1&&bits_after==bits_before+1);
    alpha_file_key old;assert(alpha_session_key(mount,&stale,&old)==ESTALE);
    alpha_file_key replacement;alpha_session_token fresh=open_file("/replacement",O_CREAT|O_RDWR,&replacement);
    assert(replacement.inode==key.inode&&replacement.incarnation!=key.incarnation);
    write_pattern(&fresh,8197,73);check_pattern(&fresh,8197,73);check_pattern(&other,8192,19);
    printf("RECOVERY case=%s inode=%llu new_incarnation=%llu old_incarnation=%llu free_before=%u free_after=%u record=%zu peak=%zu pool=%zu coordination=%zu error_seq=%llu\n",
        argv[2],(unsigned long long)replacement.inode,(unsigned long long)replacement.incarnation,
        (unsigned long long)key.incarnation,free_before,free_after,view.record_bytes,view.peak_bytes,view.pool_bytes,view.coordination_bytes,(unsigned long long)view.error_seq);
    alpha_file_key unused_key;alpha_session_token unused=open_file("/unused_deletion",O_CREAT|O_RDWR,&unused_key);
    OK(ext4_fremove("/unused_deletion"));OK(alpha_session_release(mount,&unused));
    puts("PASS completed_inode_left_unreused_for_independent_fsck");
    OK(alpha_session_release(mount,&fresh));OK(alpha_session_release(mount,&other));OK(alpha_detach(mount));
    if(!strcmp(argv[2],"mount_reuse")) {
        uint64_t old_serial=view.serial,old_mount=key.mount;
        OK(ext4_mount("test","/",false));OK(alpha_attach("/",&mount));OK(alpha_recovery_enable(mount));
        alpha_session_token next=open_file("/second_doomed",O_CREAT|O_RDWR,&key);
        assert(key.mount!=old_mount);OK(ext4_fremove("/second_doomed"));
        alpha_device_fault(ALPHA_FAIL_BEFORE,2,1,0);assert(alpha_session_release(mount,&next)==EIO);
        struct alpha_recovery_view pending=status();assert(pending.serial>old_serial);
        uint64_t writes=alpha_device_writes();assert(alpha_recovery_tick(mount,old_serial)==ESTALE);
        assert(alpha_device_writes()==writes&&status().active_records==1);
        alpha_device_fault(ALPHA_FAULT_NONE,0,0,0);OK(alpha_recovery_tick(mount,pending.serial));OK(alpha_detach(mount));
        puts("PASS remount_rejects_old_recovery_owner_token_before_any_IO");
    }
    puts("PASS isolated_resources_reused_only_after_verified_completion_and_clean_close");return 0;
}
