#define _GNU_SOURCE
#include <signal.h>
#include <unistd.h>
#include <stdio.h>
#include <sys/wait.h>
#ifdef __loongarch__
#define SET "movgr2fr.d $f10,%0"
#define GET "movfr2gr.d %0,$f10"
#define REG "$f10"
#define FP10 (22+34+2+10)
#else
#define SET "fmv.d.x fa0,%0"
#define GET "fmv.x.d %0,fa0"
#define REG "fa0"
#define FP10 (22+32+10)
#endif
static inline void set(unsigned long x) { __asm__ volatile(SET::"r"(x):REG); }
static inline unsigned long get(void) { unsigned long x; __asm__ volatile(GET:"=r"(x)); return x; }
static pid_t me;
static volatile sig_atomic_t bad;
static void inner(int sig,siginfo_t *si,void *ctx) {
    unsigned long *words=(unsigned long*)ctx;
    if(words[FP10]!=0x2222) bad=1;
    words[FP10]=0x3333;
    set(0x4444);
}
static void outer(int sig) {
    set(0x2222);
    if(kill(me,SIGUSR2)||get()!=0x3333) bad=2;
    pid_t ch=fork();
    if(!ch)_exit(get()!=0x3333);
    int status;
    if(ch<0||waitpid(ch,&status,0)!=ch||status||get()!=0x3333) bad=3;
    set(0x5555);
}
int main(void) {
    struct sigaction a={.sa_handler=outer}, b={.sa_sigaction=inner,.sa_flags=SA_SIGINFO};
    me=getpid();
    if(sigaction(SIGUSR1,&a,0)||sigaction(SIGUSR2,&b,0)) return 1;
    set(0x1111);
    if(kill(me,SIGUSR1)||get()!=0x1111) bad=4;
    printf("FP nested edited frame and fork: bad=%d\n",bad);
    return bad;
}
