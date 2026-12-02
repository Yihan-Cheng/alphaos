bb=$0
newline='
'
extra_cases="$newline$1$newline"
ran="$newline"
# LTP also installs controller helpers in testcases/bin. Run ordinary,
# standalone syscall entries from the disk's own runtest manifest.
export LTPROOT="$PWD/ltp"
export PATH="$PATH:$LTPROOT/testcases/bin"
"$bb" mkdir -p /etc || exit 1
if [ ! -e /etc/passwd ]; then
    printf '%s\n' 'root:x:0:0:root:/:/bin/sh' 'daemon:x:1:1:daemon:/:/bin/false' 'nobody:x:65534:65534:nobody:/:/bin/false' > /etc/passwd || exit 1
fi
if [ ! -e /etc/group ]; then
    printf '%s\n' 'root:x:0:' 'daemon:x:1:' 'bin:x:2:' 'users:x:100:' 'nogroup:x:65534:' > /etc/group || exit 1
fi
echo "#### OS COMP TEST GROUP START ltp-${PWD##*/} ####"
run_case() {
    case "$1" in
        ''|*[!A-Za-z0-9_]*) return ;;
    esac
    case "$ran" in
        *"$newline$1$newline"*) return ;;
    esac
    executable="$LTPROOT/testcases/bin/$1"
    [ -f "$executable" ] && [ -x "$executable" ] || return
    ran="$ran$1$newline"
    echo "RUN LTP CASE $1"
    "$executable" </dev/null
    code=$?
    # The release script uses this literal for every exit status.
    echo "FAIL LTP CASE $1 : $code"
}
while read -r name program args; do
    [ -n "$name" ] && [ "$name" = "$program" ] && [ -z "$args" ] || continue
    case "$name" in
        access0[1-4]|chdir0[14]|chmod0[13567]|close0[12]|creat0[13459]|\
        dup0[1-6]|dup20[1-6]|fchmod0[1-6]|fstat0[23]|getcwd0[1-4]|\
        getegid0[12]|geteuid0[12]|getgid0[13]|getpid0[12]|getppid0[12]|getuid0[13]|lseek0[127]|lstat0[12]|\
        pread0[12]|pwrite0[12]|read0[123]|readv0[12]|rename0[13456]|\
        rmdir0[123]|stat0[123]|time01|times01|uname01|write01|writev01|\
        clock_getres01|clock_gettime0[12]|getgroups01|getpgid0[12]|getpgrp01|getsid0[12]|\
        fcntl0[1-5]|fsync0[12]|fdatasync0[12]|readlink0[12]|symlink0[123]|statfs0[12]|fstatfs0[12]|\
        accept01|accept03|alarm02|alarm03|alarm05|bind01|bind04|brk01|brk02|chown01|chown02|chown03|\
        chown04|chown05|clock_gettime04|clock_nanosleep01|clock_nanosleep04|epoll_create01|\
        epoll_create02|epoll_ctl02|epoll_ctl03|epoll_pwait02|epoll_pwait04|faccessat01|\
        faccessat02|faccessat201|faccessat202|fchown01|fchown02|fchown03|fchown04|fchown05|fcntl08|\
        fcntl12|fcntl15|fcntl29|fcntl30|fcntl34|flock01|flock03|flock04|flock06|fork01|fork03|fork04|\
        fork07|fork08|fork10|ftruncate01|ftruncate03|getdents02|getpeername01|getrandom01|getrandom02|\
        getrandom03|getrandom04|getrandom05|getrlimit01|getrlimit02|getrlimit03|getrusage01|getrusage02|\
        getsockname01|kill03|kill06|kill11|link02|link04|link05|\
        mincore02|mincore03|mkdir03|mkdir09|mlock01|mlock04|mmap02|mmap05|mmap06|mmap08|mmap09|mmap15|\
        mmap18|mmap19|mprotect05|msgctl01|msgctl02|msgctl03|msgctl04|msgctl06|msgctl12|msgrcv01|msgrcv07|\
        munlock01|nanosleep04|open01|open02|open03|open04|open08|open09|open10|openat01|pipe01|pipe03|\
        pipe06|pipe07|pipe10|pipe11|pipe12|pipe14|poll01|preadv01|preadv02|preadv03|preadv201|preadv202|\
        pselect02|pselect03|pwrite03|pwrite04|pwritev01|pwritev02|pwritev03|pwritev201|pwritev202|read04|\
        select03|sendfile02|sendfile03|sendfile04|sendfile05|sendfile06|sendfile08|setgid01|setgid03|\
        setuid01|shmat03|shmctl07|sigaltstack02|sigpending02|sigsuspend01|socket01|socket02|socketpair01|\
        socketpair02|splice01|splice02|splice03|splice04|splice07|tgkill01|tgkill03|timerfd_create01|\
        timerfd_gettime01|timerfd_settime01|tkill01|tkill02|truncate02|truncate03|uname02|uname04|\
        unlink05|unlink07|unlinkat01|utime01|utime02|utime03|utime04|utime05|utime06|utime07|utimensat01|\
        utimes01|wait01|wait02|wait401|wait402|waitpid01|waitpid03|waitpid04|waitpid06|waitpid07|\
        waitpid09|waitpid10|waitpid11|waitpid12|\
        shmat02|shmat04|shmctl02|shmdt01|shmdt02) ;;
        *) case "$extra_cases" in
            *"$newline$name$newline"*) ;;
            *) continue ;;
        esac ;;
    esac
    run_case "$name"
done < "$LTPROOT/runtest/syscalls"
# The release also contains standalone cases outside this manifest.
# Like its stock runner, invoke these binaries without extra arguments.
for name in $1; do
    run_case "$name"
done
echo "#### OS COMP TEST GROUP END ltp-${PWD##*/} ####"
