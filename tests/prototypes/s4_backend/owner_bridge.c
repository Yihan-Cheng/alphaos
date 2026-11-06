/* A test-only typed ownership bridge to the real isolated C backend. */
#include "recovery_test_helpers.h"
static alpha_session_token bridge_token,bridge_other;
static alpha_file_key bridge_key;
/* Fixed C ABI shared with the Rust host harness. */
struct alpha_owner_result { uint64_t serial; int32_t kind,error; };
_Static_assert(sizeof(struct alpha_owner_result)==16,"owner bridge ABI");
struct alpha_owner_context {uint64_t generation;bool live;};
struct alpha_owner_handle {struct alpha_owner_context *context;uint64_t generation;};
static struct alpha_owner_context bridge_context;
static unsigned bridge_case;
static bool owner_valid(const struct alpha_owner_handle *h) {
    return h && h->context==&bridge_context && bridge_context.live && h->generation==bridge_context.generation;
}
int alpha_owner_setup(const char *path,unsigned scenario,struct alpha_owner_handle *out) {
    if(bridge_context.live)return EBUSY;
    if(bridge_context.generation==UINT64_MAX)return EOVERFLOW;
    bridge_case=scenario;
    int e=ext4_device_register(alpha_device(path),"test");if(e)return e;
    e=ext4_mount("test","/",false);if(e)return e;e=alpha_attach("/",&mount);if(e)return e;
    alpha_file_key key;bridge_other=open_file("/other",O_CREAT|O_RDWR,&key);write_pattern(&bridge_other,8192,19);
    bridge_token=open_file("/doomed",O_CREAT|O_RDWR,&bridge_key);
    OK(alpha_recovery_test_direct_inode(mount,&bridge_token));
    unsigned char data[4096];fill(data,sizeof(data),31);size_t done;
    for(unsigned i=0;i<3;i++){OK(alpha_session_write_at(mount,&bridge_token,i*4096,data,4096,&done));assert(done==4096);}
    OK(alpha_session_flush(mount,&bridge_token));OK(ext4_fremove("/doomed"));
    OK(alpha_recovery_enable_direct_tail(mount));
    if(scenario==3)OK(alpha_recovery_set_budget(mount,0));
    else if(scenario!=4)alpha_device_fault(scenario==2?ALPHA_FAIL_AFTER:ALPHA_FAIL_BEFORE,2,1,0);
    bridge_context.generation++;bridge_context.live=true;
    *out=(struct alpha_owner_handle){&bridge_context,bridge_context.generation};
    return 0;
}
static void owner_result(int error,struct alpha_owner_result *out) {
    struct alpha_recovery_view v=status();out->serial=v.serial;
    if(v.active_records){out->kind=1;out->error=error==EAGAIN?0:error;}
    else if(!error && v.phase==ALPHA_NORMAL){out->kind=2;out->error=0;}
    else {out->kind=0;out->error=error;}
}
void alpha_owner_begin(const struct alpha_owner_handle *h,struct alpha_owner_result *out) {
    if(!owner_valid(h)){*out=(struct alpha_owner_result){0,0,ESTALE};return;}
    owner_result(alpha_session_release(mount,&bridge_token),out);
}
void alpha_owner_advance(const struct alpha_owner_handle *h,uint64_t serial,struct alpha_owner_result *out) {
    if(!owner_valid(h)){*out=(struct alpha_owner_result){0,0,ESTALE};return;}
    owner_result(alpha_recovery_tick(mount,serial),out);
}
void alpha_owner_repeat_failure(unsigned count) { alpha_device_fault(ALPHA_FAIL_AFTER,1,count,0); }
void alpha_owner_clear_fault(void) { alpha_device_fault(ALPHA_FAULT_NONE,0,0,0); }
void alpha_owner_check_gate(void) { check_gate(&bridge_other); }
int alpha_owner_pending(void) { return status().active_records!=0; }
void alpha_owner_restore_budget(void) { OK(alpha_recovery_set_budget(mount,status().record_bytes)); }
int alpha_owner_finish(const struct alpha_owner_handle *h) {
    if(!owner_valid(h))return ESTALE;
    struct alpha_recovery_view v=status();assert(!v.active_records&&v.completed_batches==4&&v.released_data_blocks==3);
    assert(v.first_error==(bridge_case==3||bridge_case==4?0:EIO));
    alpha_session_token fresh=open_file("/replacement",O_CREAT|O_RDWR,&bridge_key);write_pattern(&fresh,8197,73);
    check_pattern(&bridge_other,8192,19);check_pattern(&fresh,8197,73);
    OK(alpha_session_release(mount,&fresh));OK(alpha_session_release(mount,&bridge_other));OK(alpha_detach(mount));bridge_context.live=false;
    return 0;
}
