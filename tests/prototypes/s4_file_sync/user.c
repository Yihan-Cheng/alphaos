#include <stdio.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include <sys/mman.h>
#include <string.h>
#include <stdlib.h>
int main(int argc,char **argv){
 const char *names[]={"/home/s4-normal","/home/s4-submit","/home/s4-barrier"};
 for(int i=0;i<3;i++){
  int fd=open(names[i],O_CREAT|O_RDWR|O_TRUNC,0600);if(fd<0)return 10;
  int r=fsync(fd),e=errno;
  printf("S4_USER_FSYNC case=%d ret=%d errno=%d\n",i,r,e);
  if((i==0&&r)||(i!=0&&(r!=-1||e!=EIO)))return 11;
  if(fsync(fd))return 12;
  close(fd);
 }
 puts("S4_USER_METADATA_PASS");
 int fd=open("/home/s4-page",O_RDWR);if(fd<0)return 20;
 volatile unsigned char *p=mmap(0,4096,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
 if(p==MAP_FAILED)return 21;
 unsigned char initial=p[0];if(initial!='Q')return 22;
 for(int round=0;round<3;round++){
  unsigned char value='A'+round;
  for(int j=0;j<4096;j++)p[j]=value;
  if(fsync(fd))return 23;
  printf("S4_USER_ROUND round=%d value=%d fsync=ok\n",round,value);
 }
 volatile unsigned char *alias=mmap(0,4096,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
 if(alias==MAP_FAILED||alias[0]!='C')return 24;
 for(int j=0;j<4096;j++)alias[j]='D';
 if(fsync(fd)||p[0]!='D')return 25;
 for(int j=0;j<4096;j++)p[j]='E';
 if(fsync(fd)||alias[4095]!='E')return 26;
 puts("S4_USER_SHARED_PASS rounds=5 aliases=2");
 munmap((void*)alias,4096);munmap((void*)p,4096);close(fd);
 return 0;
}
