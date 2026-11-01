/* AlphaOS S3-03 isolated measurement, not part of the locked ABI probe/image. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#define LEN 8197
#define LOOPS 16
#define REQUIRE(x) do {if(!(x)){fprintf(stderr,"S3_ERROR line=%d errno=%d\n",__LINE__,errno);return 1;}}while(0)
static unsigned char expected(size_t i,int round,int buffered){
 if(buffered)return (unsigned char)(i*17+round*3);
 return (i==0||i==4096||i==8196)?(unsigned char)(round+0x60):0x41;
}
static uint64_t nanos(struct timespec t){return (uint64_t)t.tv_sec*1000000000ull+t.tv_nsec;}
int main(int argc,char **argv){
 REQUIRE(argc==3);
 const char *mode=argv[1],*phase=argv[2];
 int buffered=!strcmp(mode,"buffered");
 REQUIRE(buffered||!strcmp(mode,"shared-write-first")||!strcmp(mode,"shared-read-first"));
 unsigned char buf[LEN];struct stat st;
 int fd=open("/home/s3-seed.bin",O_RDWR);REQUIRE(fd>=0);
 REQUIRE(fstat(fd,&st)==0&&st.st_size==LEN);
 REQUIRE(read(fd,buf,LEN)==LEN);
 if(!strcmp(phase,"read")){
  for(size_t i=0;i<LEN;i++)if(buf[i]!=expected(i,LOOPS,buffered)){
   fprintf(stderr,"S3_MISMATCH offset=%zu actual=%u expected=%u\n",i,buf[i],expected(i,LOOPS,buffered));return 1;
  }
  REQUIRE(close(fd)==0);
  printf("S3_READ mode=%s bytes=%d contract=PASS\n",mode,LEN);return 0;
 }
 REQUIRE(!strcmp(phase,"write"));
 /* Untimed full read warms the guest file cache with clean, offline-seeded pages. */
 for(size_t i=0;i<LEN;i++)REQUIRE(buf[i]==0x41);
 volatile unsigned char *map=NULL;
 if(!buffered){
  map=mmap(NULL,LEN,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);REQUIRE(map!=MAP_FAILED);
  if(!strcmp(mode,"shared-read-first")){
   /* Force READ faults before stores. Do not create dirty pages with setup writes. */
   REQUIRE(map[0]==0x41&&map[4096]==0x41&&map[8196]==0x41);
  }
 }
 struct timespec begin,end;REQUIRE(clock_gettime(CLOCK_MONOTONIC,&begin)==0);
 for(int round=1;round<=LOOPS;round++){
  if(buffered){
   for(size_t i=0;i<LEN;i++)buf[i]=expected(i,round,1);
   REQUIRE(lseek(fd,0,SEEK_SET)==0);REQUIRE(write(fd,buf,LEN)==LEN);
  }else{
   map[0]=(unsigned char)(round+0x60);map[4096]=(unsigned char)(round+0x60);map[8196]=(unsigned char)(round+0x60);
  }
  REQUIRE(fsync(fd)==0);
 }
 REQUIRE(clock_gettime(CLOCK_MONOTONIC,&end)==0);REQUIRE(nanos(end)>=nanos(begin));
 /* Check cache-visible contents, then independently verify disk in another VM. */
 REQUIRE(lseek(fd,0,SEEK_SET)==0);REQUIRE(read(fd,buf,LEN)==LEN);
 for(size_t i=0;i<LEN;i++)REQUIRE(buf[i]==expected(i,LOOPS,buffered));
 if(map)REQUIRE(munmap((void*)map,LEN)==0);
 REQUIRE(close(fd)==0);
 printf("S3_BENCH mode=%s ns=%llu iterations=%d bytes=%d contract=PASS\n",mode,(unsigned long long)(nanos(end)-nanos(begin)),LOOPS,buffered?LEN:3);
 return 0;
}
