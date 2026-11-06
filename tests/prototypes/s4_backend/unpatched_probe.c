/* Negative control: same real I/O failure through the untouched pinned C implementation. */
#include <ext4.h>
#include <ext4_oflags.h>
#include <ext4_errno.h>
#include "device.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
int main(int argc,char **argv) {
    assert(argc==2);assert(!ext4_device_register(alpha_device(argv[1]),"test"));assert(!ext4_mount("test","/",false));
    ext4_file f;assert(!ext4_fopen2(&f,"/fault",O_CREAT|O_RDWR));char bytes[8192];memset(bytes,'B',sizeof(bytes));size_t done;
    assert(!ext4_fwrite(&f,bytes,sizeof(bytes),&done));assert(!ext4_cache_flush("/"));f.fpos=0;
    alpha_arm_next_device_write();int e=ext4_fwrite(&f,bytes,sizeof(bytes),&done);
    printf("UNPATCHED_WRITE_ERROR errno=%d done=%zu device_errors=%u\n",e,done,alpha_device_errors());
    assert(e==0 && done<sizeof(bytes) && alpha_device_errors()==1);
    puts("NEGATIVE_CONTROL_CONFIRMED write_error_is_overwritten");return 0;
}
