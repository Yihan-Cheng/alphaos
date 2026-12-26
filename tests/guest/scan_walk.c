#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>

static __attribute__((noinline)) const uint64_t *end_word(const uint64_t *p, uint64_t x) {
    while (*(const volatile uint64_t *)p == x) ++p;
    return p;
}
static __attribute__((noinline)) const uint64_t *head_word(const uint64_t *p, const uint64_t *end, uint64_t x) {
    while (p != end && *(const volatile uint64_t *)p == x) ++p;
    return p;
}

int main(void) {
    const int n = 128 * 512;
    const uint64_t fill = 0xf0eadbdc03020100ULL;
    uint64_t *v = mmap(NULL, (n+512)*8, PROT_READ|PROT_WRITE,
        MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    if (v == MAP_FAILED || mprotect(v+n,4096,PROT_NONE)) return 1;
    for (int i=0;i<n;i++) v[i]=fill;
    v[n-1]=7;
    for (int i=0;i<190;i++) {
        int stop=(i<80?n-1:n-1-(i*997)%(n-2));
        v[stop]=8;
        if (end_word(v,fill)!=v+stop) return 2;
        if (head_word(v,v+stop/2,fill)!=v+stop/2) return 3;
        if (stop!=n-1) v[stop]=fill;
    }
    int child=fork(), status;
    if (child==0) {
        v[n/3]=18;
        _exit(end_word(v,fill)==v+n/3 ? 0 : 4);
    }
    if(child<0 || waitpid(child,&status,0)!=child || status || end_word(v,fill)!=v+n-1) return 5;
    if (mprotect(v+1024,4096,PROT_READ) || end_word(v,fill)!=v+n-1) return 6;
    if (mprotect(v+1024,4096,PROT_READ|PROT_WRITE)) return 7;
    v[1069]=9;
    if (end_word(v,fill)!=v+1069) return 8;
    if(munmap(v,(n+512)*8)) return 9;
    puts("SCAN WALK PASS bounded, mutation, COW, guard");
    return 0;
}
