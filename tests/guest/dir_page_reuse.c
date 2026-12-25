#define _GNU_SOURCE
#include <unistd.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <string.h>
#define CHECK(c) do { if(!(c)){printf("DEEP FAIL at %d %s errno %d\n",__LINE__,#c,errno);return 1;}}while(0)
#define P 4096
static char a[96],b[96],buf[P],buf2[P];
static int nameop(const char *root){
  struct stat st,s2;
  for(int i=0;i<2;++i){
    snprintf(a,sizeof a,"%s/%d",root,i);
    CHECK(!mkdir(a,0700));
  }
  for(int n=32;n<=512;n*=2){
    for(int i=0;i<n;++i){
      snprintf(a,sizeof a,"%s/%d/%d",root,i&1,i);
      snprintf(b,sizeof b,"%s/%d/%d",root,1-(i&1),i);
      int f=open(a,O_CREAT|O_RDWR|O_EXCL,0600);
      CHECK(f>=0);
      CHECK(write(f,&i,4)==4 && !fstat(f,&st));
      CHECK(!rename(a,b));
      CHECK(!stat(b,&s2) && st.st_ino==s2.st_ino);
      CHECK(stat(a,&s2)==-1 && errno==ENOENT);
      CHECK(!close(f));
    }
    for(int i=n-1;i>=0;--i){
      snprintf(b,sizeof b,"%s/%d/%d",root,1-(i&1),i);
      int f=open(b,O_RDONLY),v=-1;
      CHECK(f>=0 && read(f,&v,4)==4 && v==i);
      CHECK(!close(f) && !unlink(b));
      CHECK(stat(b,&s2)==-1 && errno==ENOENT);
    }
  }
  printf("DEEP name PASS %s\n",root);return 0;
}
static int data(const char *root){
  snprintf(a,sizeof a,"%s/large",root);
  int f=open(a,O_CREAT|O_RDWR|O_EXCL,0600);
  CHECK(f>=0);
  struct stat meta;CHECK(!fstat(f,&meta) && meta.st_blksize==P);
  for(int i=0;i<519;++i){
    memset(buf,i%199+1,P);
    int size=i%3==0?1024:P;
    for(int j=0;j<P;j+=size)CHECK(write(f,buf+j,size)==size);
  }
  unsigned char *p=mmap(NULL,P*519,PROT_READ|PROT_WRITE,MAP_PRIVATE,f,0);
  CHECK(p!=MAP_FAILED);
  for(int i=0;i<519;++i)CHECK(p[P*i]==i%199+1 && p[P*(i+1)-1]==i%199+1);
  p[256*P]=247;
  CHECK(pread(f,buf2,1,P*256)==1 && buf2[0]==256%199+1);
  CHECK(!munmap(p,P*519));
  CHECK(!ftruncate(f,P*64+23));
  CHECK(pwrite(f,"A",1,P*256+1)==1);
  CHECK(pread(f,buf2,P,P*64)==P);
  for(int i=0;i<P;i++)CHECK(buf2[i]==(i<23?65:0));
  CHECK(pread(f,buf2,2,P*256)==2 && !buf2[0] && buf2[1]=='A');
  CHECK(!close(f)&&!unlink(a));printf("DEEP data PASS %s\n",root);return 0;
}
int main(){
  alarm(45);
  CHECK(!mkdir("/var/tmp/deep",0700));
  CHECK(!mount("tmpfs","/var/tmp/deep","tmpfs",0,NULL));
  CHECK(!nameop("/var/tmp/deep"));
  CHECK(!data("/var/tmp/deep"));
  CHECK(!data("/musl"));
  puts("DEEP PASS rename, refill, 519 pages, COW, sparse, truncate");return 0;
}
