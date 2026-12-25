#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <errno.h>
#define CHECK(x) do {if(!(x)){dprintf(1,"ZERO RUN FAIL line %d errno %d\n",__LINE__,errno);_exit(1);}}while(0)
enum {P=4096, N=P*4};
static char data[N];
int main(void) {
    const char *path="/var/tmp/test-sparse";
    for(int i=0;i<4;i++) for(int op=0;op<4;op++){
        int len=(i+1)*P-53;
        char *s=mmap(0,N+P,PROT_READ|PROT_WRITE,MAP_ANONYMOUS|MAP_PRIVATE,-1,0);
        CHECK(s!=MAP_FAILED);
        memset(data,0x5b,N);
        int fd=open(path,O_CREAT|O_RDWR|O_EXCL,0600);
        CHECK(fd>=0 && write(fd,data,len)==len && !close(fd) && !unlink(path));
        fd=open(path,O_CREAT|O_RDWR|O_EXCL,0600);
        if(op==3) s[73+len-1]=0x4c;
        CHECK(fd>=0 && write(fd,s+73,len)==len);
        s[73]=42;
        struct stat st;
        CHECK(fstat(fd,&st)==0 && st.st_size==len && st.st_blocks==8*(i+1));
        if(op==1) CHECK(pwrite(fd,"m",1,32)==1);
        if(op==2) CHECK(!ftruncate(fd,17) && !ftruncate(fd,len));
        CHECK(pread(fd,data,len,0)==len);
        for(int j=0;j<len;j++) CHECK(data[j]==(op==1&&j==32?'m':op==3&&j==len-1?0x4c:0));
        char *p=mmap(0,len,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
        CHECK(p!=MAP_FAILED && !memcmp(p,data,len));
        for(int j=len;j<(i+1)*P;j++) CHECK(!p[j]);
        p[len-1]=19;
        CHECK(pread(fd,data,1,len-1)==1 && data[0]==19);
        CHECK(!unlink(path)&&!close(fd)&&!munmap(p,len)&&!munmap(s,N+P));
    }
    puts("ZERO RUN PASS 16 cycles, prior contents, partial pages, COW, truncation and shared promotion");
}
