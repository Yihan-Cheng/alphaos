#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { fprintf(stderr,"PROBE_FAIL %s line=%d errno=%d\n",mode,__LINE__,errno); return 1; } } while(0)
int main(int argc,char **argv) {
 const char *mode=argc>1?argv[1]:"";
 char path[128]; snprintf(path,sizeof(path),"/home/probe-%ld-%s",(long)getpid(),mode);
 if (!strcmp(mode,"clock")) {
  struct timespec a,b,t={0,1000000}; struct utsname u;
  CHECK(getpid()>0); CHECK(uname(&u)==0 && u.sysname[0]);
  CHECK(clock_gettime(CLOCK_MONOTONIC,&a)==0); CHECK(nanosleep(&t,NULL)==0);
  CHECK(clock_gettime(CLOCK_MONOTONIC,&b)==0); CHECK(b.tv_sec>a.tv_sec || (b.tv_sec==a.tv_sec && b.tv_nsec>=a.tv_nsec));
  struct timespec deadline = b;
  deadline.tv_nsec += 1000000;
  if (deadline.tv_nsec >= 1000000000) {
   deadline.tv_sec++;
   deadline.tv_nsec -= 1000000000;
  }
  CHECK(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL) == 0);
  CHECK(clock_gettime(CLOCK_MONOTONIC, &b) == 0);
  CHECK(b.tv_sec > deadline.tv_sec ||
        (b.tv_sec == deadline.tv_sec && b.tv_nsec >= deadline.tv_nsec));
  CHECK(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL) == 0);
  CHECK(clock_nanosleep(CLOCK_MONOTONIC, ~TIMER_ABSTIME, &t, NULL) == EINVAL);
 } else if (!strcmp(mode,"fd")) {
  char b[16]={0},renamed[144];struct stat st;
  int fd=open(path,O_CREAT|O_TRUNC|O_RDWR,0600);CHECK(fd>=0);
  CHECK(write(fd,"abcdef",6)==6);CHECK(lseek(fd,0,SEEK_SET)==0);
  int other=dup(fd);CHECK(other>=0);CHECK(read(other,b,6)==6 && !memcmp(b,"abcdef",6));
  CHECK(fstat(fd,&st)==0 && st.st_size==6);CHECK(close(other)==0);
  snprintf(renamed,sizeof(renamed),"%s-renamed",path);CHECK(rename(path,renamed)==0);
  CHECK(close(fd)==0);CHECK(unlink(renamed)==0);
 } else if (!strcmp(mode,"pipe")) {
  int f[2],st;char b[8]={0};CHECK(pipe(f)==0);pid_t p=fork();CHECK(p>=0);
  if(!p){close(f[0]);if(write(f[1],"child",5)!=5)_exit(3);close(f[1]);_exit(9);}
  close(f[1]);CHECK(read(f[0],b,5)==5 && !memcmp(b,"child",5));close(f[0]);
  CHECK(waitpid(p,&st,0)==p && WIFEXITED(st) && WEXITSTATUS(st)==9);
 } else if (!strcmp(mode,"vm")) {
  int st;unsigned char *p=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
  CHECK(p!=MAP_FAILED);p[0]=0x12;CHECK(mprotect(p,4096,PROT_READ)==0);CHECK(p[0]==0x12);
  CHECK(mprotect(p,4096,PROT_READ|PROT_WRITE)==0);pid_t c=fork();CHECK(c>=0);
  if(!c){p[0]=0x34;_exit(p[0]==0x34?7:3);}
  CHECK(waitpid(c,&st,0)==c && WIFEXITED(st) && WEXITSTATUS(st)==7);CHECK(p[0]==0x12);CHECK(munmap(p,4096)==0);
 } else if (!strcmp(mode,"stress")) {
  int st,first=-1;
  for(int i=0;i<128;i++){int fd=open(path,O_CREAT|O_TRUNC|O_RDWR,0600);CHECK(fd>=0);if(first<0)first=fd;CHECK(fd==first);CHECK(write(fd,"test",4)==4);CHECK(close(fd)==0);CHECK(unlink(path)==0);}
  for(int i=0;i<32;i++){pid_t p=fork();CHECK(p>=0);if(!p)_exit(i%16);CHECK(waitpid(p,&st,0)==p && WIFEXITED(st) && WEXITSTATUS(st)==i%16);}
 } else if (!strcmp(mode,"sync-errors")) {
  errno=0;CHECK(fsync(-1)==-1 && errno==EBADF);errno=0;CHECK(fdatasync(-1)==-1 && errno==EBADF);
  int f[2];CHECK(pipe(f)==0);errno=0;CHECK(fsync(f[1])==-1 && errno==EINVAL);close(f[0]);close(f[1]);
 } else if (!strcmp(mode,"persist-write")) {
  unsigned char buf[8197];for(size_t i=0;i<sizeof(buf);i++)buf[i]=(unsigned char)(i*17+3);
  int fd=open("/home/alphaos-persist.bin",O_CREAT|O_TRUNC|O_RDWR,0600);CHECK(fd>=0);
  CHECK(write(fd,buf,sizeof(buf))==(ssize_t)sizeof(buf));CHECK(fsync(fd)==0);CHECK(close(fd)==0);
 } else if (!strcmp(mode,"persist-read")) {
  unsigned char buf[8198];struct stat st;int fd=open("/home/alphaos-persist.bin",O_RDONLY);CHECK(fd>=0);
  CHECK(fstat(fd,&st)==0 && st.st_size==8197);CHECK(read(fd,buf,sizeof(buf))==8197);
  for(size_t i=0;i<8197;i++)CHECK(buf[i]==(unsigned char)(i*17+3));CHECK(close(fd)==0);
 } else {fprintf(stderr,"unknown probe mode\n");return 2;}
 printf("PROBE %s PASS\n",mode);return 0;
}
