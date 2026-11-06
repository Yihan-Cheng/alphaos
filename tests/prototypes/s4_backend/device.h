#ifndef ALPHA_DEVICE_H
#define ALPHA_DEVICE_H
#include <ext4_blockdev.h>
struct ext4_blockdev *alpha_device(const char *path);
void alpha_arm_next_device_write(void);
unsigned alpha_device_errors(void);
enum alpha_fault_mode { ALPHA_FAULT_NONE, ALPHA_FAIL_BEFORE, ALPHA_FAIL_AFTER,
    ALPHA_FAIL_PREFIX, ALPHA_FLUSH_BEFORE, ALPHA_FLUSH_AFTER, ALPHA_READ_FAIL };
void alpha_device_fault(unsigned mode,unsigned nth,unsigned count,size_t prefix);
void alpha_device_on_write(void (*hook)(void));
uint64_t alpha_device_writes(void);
size_t alpha_device_failed_bytes(void);
#endif
