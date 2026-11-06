/* New AlphaOS disposable-image test driver. Actual pread/pwrite failures enter lwext4. */
#define _FILE_OFFSET_BITS 64
#include <ext4_blockdev.h>
#include <ext4_errno.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
#include "device.h"
static int fd=-1;
static const char *image;
static unsigned fail_write, observed_errors;
static unsigned fault_mode,fault_skip,fault_count;
static size_t fault_prefix,failed_bytes;
static uint64_t write_calls;
static void (*write_hook)(void);
void alpha_device_on_write(void (*hook)(void)){write_hook=hook;}
void alpha_device_fault(unsigned mode,unsigned nth,unsigned count,size_t prefix) {
    fault_mode=mode;fault_skip=nth;fault_count=count;fault_prefix=prefix;failed_bytes=0;fail_write=0;
}
uint64_t alpha_device_writes(void){return write_calls;}
size_t alpha_device_failed_bytes(void){return failed_bytes;}
static bool trigger(unsigned first,unsigned last) {
    if(fault_mode<first || fault_mode>last || !fault_count)return false;
    if(fault_skip>1){fault_skip--;return false;}
    fault_count--;return true;
}
static int open_dev(struct ext4_blockdev *d) {
    struct stat s;fd=open(image,O_RDWR);if(fd<0||fstat(fd,&s))return EIO;
    d->part_size=(uint64_t)s.st_size;d->bdif->ph_bcnt=d->part_size/512;return EOK;
}
static int close_dev(struct ext4_blockdev *d) { (void)d;int e=fsync(fd);int c=close(fd);fd=-1;return e||c?EIO:EOK; }
static int read_dev(struct ext4_blockdev *d,void *buffer,uint64_t block,uint32_t count) {
    (void)d;size_t bytes=(size_t)count*512;
    if(trigger(ALPHA_READ_FAIL,ALPHA_READ_FAIL)){observed_errors++;return EIO;}
    ssize_t n=pread(fd,buffer,bytes,(off_t)(block*512));return n==(ssize_t)bytes?EOK:EIO;
}
static int write_dev(struct ext4_blockdev *d,const void *buffer,uint64_t block,uint32_t count) {
    (void)d;write_calls++;size_t bytes=(size_t)count*512;
    if(write_hook){void (*hook)(void)=write_hook;write_hook=NULL;hook();}
    if(fail_write){fail_write=0;observed_errors++;failed_bytes=0;return EIO;}
    if(trigger(ALPHA_FAIL_BEFORE,ALPHA_FAIL_PREFIX)) {
        observed_errors++;
        size_t amount=fault_mode==ALPHA_FAIL_BEFORE?0:(fault_mode==ALPHA_FAIL_AFTER?bytes:fault_prefix);
        if(amount>bytes)amount=bytes;
        ssize_t n=amount?pwrite(fd,buffer,amount,(off_t)(block*512)):0;
        failed_bytes=n>0?(size_t)n:0;
        return EIO;
    }
    ssize_t n=pwrite(fd,buffer,bytes,(off_t)(block*512));return n==(ssize_t)bytes?EOK:EIO;
}
int alpha_recovery_barrier(struct ext4_blockdev *d) {
    (void)d;bool fail=trigger(ALPHA_FLUSH_BEFORE,ALPHA_FLUSH_AFTER);
    if(fail && fault_mode==ALPHA_FLUSH_BEFORE){observed_errors++;return EIO;}
    int result=fsync(fd)?EIO:EOK;
    if(fail){observed_errors++;return EIO;}
    return result;
}
EXT4_BLOCKDEV_STATIC_INSTANCE(test_device,512,0,open_dev,read_dev,write_dev,close_dev,0,0);
struct ext4_blockdev *alpha_device(const char *path) { image=path;return &test_device; }
void alpha_arm_next_device_write(void) {fail_write=1;}
unsigned alpha_device_errors(void) {return observed_errors;}
