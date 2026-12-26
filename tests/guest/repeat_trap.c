#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <errno.h>

#define CHECK(x) do { if (!(x)) { printf("REPEAT FAIL at %d errno %d\n",__LINE__,errno);exit(1); } } while (0)
#ifndef SYS_newfstatat
#define SYS_newfstatat 79 /* generic LP64 fstatat */
#endif
#define PG 4096
#define N (16*PG)
static const unsigned char table[32*PG] __attribute__((aligned(PG))) = {[0 ... 32*PG-1]=71};
static volatile sig_atomic_t alarms;
static void caught(int sig) { if(sig==SIGALRM) alarms++; }
static void child_pages(void) {
    volatile unsigned char *p=(volatile unsigned char *)(uintptr_t)table;
    for(int i=0;i<32;i++) CHECK(p[i*PG]==71);
    int c=fork(),status;
    CHECK(c>=0);
    if(!c) {
        CHECK(!mprotect((void *)(p+5*PG),PG,PROT_READ|PROT_WRITE));
        p[5*PG]=81;
        CHECK(p[5*PG]==81);
        _exit(0);
    }
    CHECK(waitpid(c,&status,0)==c && status==0);
    for(int i=0;i<32;i++) CHECK(p[i*PG]==71);
}

static void shifted(int shift) {
    int f[2];
    unsigned char *p=mmap(NULL,N,3,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    unsigned char *base=mmap(NULL,N+2*PG,3,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(p!=MAP_FAILED && base!=MAP_FAILED && !pipe(f));
    unsigned char *q=base+shift;
    for(int i=0;i<N;i++) p[i]=i*13+(i/PG)*5;
    memset(base,0xa9,N+2*PG);
    for(int round=0;round<16;round++){
        unsigned char expected=p[4*PG];
        CHECK(write(f[1],p,N)==N);
        if(round==3) p[4*PG]++;
        if(round==6) q[10*PG]^=0xff;
        q[0]=q[N-1]=0;
        if(round==10){
            CHECK(read(f[0],q,19)==19 && read(f[0],q+19,N-19)==N-19);
        }else CHECK(read(f[0],q,N)==N);
        CHECK(q[-1]==0xa9 && q[N]==0xa9 && q[4*PG]==expected);
        CHECK(!memcmp(p,q,4*PG) && !memcmp(p+4*PG+1,q+4*PG+1,N-4*PG-1));
    }
    close(f[1]);CHECK(!read(f[0],q,N));close(f[0]);
    CHECK(!munmap(base,N+2*PG) && !munmap(p,N));
}

int main(void) {
    alarm(20);
    child_pages();
    shifted(1);shifted(128);shifted(4095);
    int z=open("/dev/zero",O_RDONLY),d=open("/dev/null",O_WRONLY);
    CHECK(z>=0 && d>=0);
    unsigned char b[16];
    memset(b,22,16);
    for(int i=0;i<800;i++){
        b[0]=33;
        CHECK(read(z,b,1)==1 && b[0]==0 && b[1]==22);
    }
    CHECK(lseek(z,0,SEEK_CUR)==800);
    for(int i=0;i<800;i++) CHECK(write(d,b,5)==5);
    CHECK(write(d,(void*)1,5)<0 && errno==EFAULT);
    CHECK(write(z,b,5)<0 && errno==EBADF);
    CHECK(read(z,b,8)==8 && b[7]==0 && b[8]==22);
    struct sigaction sa={.sa_handler=caught},old;
    CHECK(!sigaction(SIGALRM,&sa,NULL));
    for(int i=0;i<100;i++) {
        if(i==61) sigaddset(&sa.sa_mask,SIGUSR2);
        CHECK(!sigaction(SIGALRM,&sa,&old));
        CHECK(old.sa_handler==caught && (sigismember(&old.sa_mask,SIGUSR2)!=0)==(i>61));
    }
    struct itimerval it={.it_value={.tv_usec=6000}};
    CHECK(!setitimer(ITIMER_REAL,&it,NULL));
    for(int i=0;i<2000000 && !alarms;i++) CHECK(write(d,b,4)==4);
    CHECK(alarms==1);close(z);close(d);
    int fd=open("/var/tmp/repeat",O_RDWR|O_CREAT|O_TRUNC,0600);
    CHECK(fd>=0 && write(fd,"abc",3)==3);
    uint64_t fields[16],cmp[16];
    char path[8]={0};
    CHECK(!syscall(SYS_newfstatat,fd,path,cmp,AT_EMPTY_PATH));
    for(int i=0;i<120;i++) {
        memset(fields,255,sizeof(fields));
        CHECK(!syscall(SYS_newfstatat,fd,path,fields,AT_EMPTY_PATH));
        CHECK(!memcmp(fields,cmp,sizeof(fields)));
    }
    *path='q';
    CHECK(syscall(SYS_newfstatat,fd,path,fields,AT_EMPTY_PATH)==-1);
    *path=0;
    CHECK(write(fd,"def",3)==3);
    CHECK(!syscall(SYS_newfstatat,fd,path,fields,AT_EMPTY_PATH) && fields[6]==6);
    uint64_t xa[32],xb[32];
    for(int i=0;i<31;i++){
        memset(fields,0x99,sizeof(fields));
        CHECK(!syscall(80,fd,fields) && fields[6]==6 && fields[15]==0);
    }
    for(int i=0;i<90;i++){
        uint64_t *out=i<45?xa:xb;
        memset(out,0xac,256);
        int flags=AT_EMPTY_PATH | (i>=30 ? 0x800 : 0);
        CHECK(!syscall(291,fd,path,flags,2047,out) && out[5]==6 && out[31]==0 && !(out[3]>>48));
    }
    CHECK(!memcmp(xa,xb,sizeof xa));
    unsigned char *guard=mmap(NULL,2*PG,3,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    CHECK(guard!=MAP_FAILED && !mprotect(guard+PG,PG,PROT_NONE));
    CHECK(syscall(291,fd,path,AT_EMPTY_PATH,2047,guard+PG-200)==-1 && errno==EFAULT);
    CHECK(!munmap(guard,PG*2));
    int other=open("/var/tmp/other",O_RDWR|O_CREAT|O_TRUNC,0600);
    CHECK(other>=0 && write(other,"a",1)==1);
    // Reuse the same address for different absolute names and lengths.
    // Match both path APIs against the open inode, including after unlink.
    char absolute[32]="/var/tmp/repeat";
    for(int i=0;i<8;i++) {
        strcpy(absolute,i<4?"/var/tmp/repeat":"/var/tmp/other");
        CHECK(!syscall(SYS_newfstatat,AT_FDCWD,absolute,fields,0));
        CHECK(fields[6]==(i<4?6:1));
        CHECK(!syscall(291,AT_FDCWD,absolute,0,2047,xb));
        CHECK(xb[4]==fields[1] && xb[5]==fields[6] && (xb[4]==xa[4])==(i<4));
    }
    absolute[sizeof("/var/tmp/other")-2]='x';
    CHECK(syscall(291,AT_FDCWD,absolute,0,2047,xb)==-1 && errno==ENOENT);
    CHECK(!syscall(291,fd,path,AT_EMPTY_PATH,2047,xb) && xb[5]==6);
    CHECK(dup2(other,fd)==fd && !close(other));
    CHECK(!syscall(291,fd,path,AT_EMPTY_PATH,2047,xb) && xb[5]==1 && xb[4]!=xa[4]);
    CHECK(!syscall(80,fd,fields) && fields[6]==1);
    CHECK(!close(fd) && !unlink("/var/tmp/repeat") && !unlink("/var/tmp/other"));
    strcpy(absolute,"/var/tmp/repeat");
    CHECK(syscall(SYS_newfstatat,AT_FDCWD,absolute,fields,0)==-1 && errno==ENOENT);
    static char files[96][64] __attribute__((aligned(8)));
    static unsigned char data[12288] __attribute__((aligned(4096)));
    static unsigned char dest[12288];
    int len[96];
    for(int i=0;i<96;i++){
        snprintf(files[i],64,i%3 ? "/var/tmp/%d" : "/var/tmp/k%d",i);
        len[i]=1+(i*179)%sizeof(data);
    }
    for(int round=0;round<4;round++){
        memset(data,round+1,sizeof data);
        for(int i=0;i<96;i++){
            int n=open(files[i],O_CREAT|O_EXCL|O_RDWR,0600);
            CHECK(n>=0 && write(n,data,len[i])==len[i] && !close(n));
        }
        for(int i=0;i<96;i++){
            int n=open(files[i],O_RDONLY);
            CHECK(n>=0 && read(n,dest,sizeof dest)==len[i] && !memcmp(dest,data,len[i]) && !close(n));
        }
        int held=open(files[37],O_RDONLY);
        CHECK(held>=0);
        for(int i=95;i>=0;i--) CHECK(!unlink(files[i]));
        CHECK(read(held,dest,sizeof dest)==len[37] && !memcmp(dest,data,len[37]) && !close(held));
        CHECK(unlink(files[0])==-1 && errno==ENOENT);
    }
    puts("REPEAT PASS private ELF, shifted pipes, zero, discard, timer, signal, fstatat, fstat, statx, guard, dup2, mixed file lifecycle");
    return 0;
}
