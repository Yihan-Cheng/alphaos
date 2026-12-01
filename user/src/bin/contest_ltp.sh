bb=$0
# LTP also installs controller helpers in testcases/bin. Run ordinary,
# standalone syscall entries from the disk's own runtest manifest.
export LTPROOT="$PWD/ltp"
export PATH="$PATH:$LTPROOT/testcases/bin"
"$bb" mkdir -p /etc || exit 1
if [ ! -e /etc/passwd ]; then
    printf '%s\n' 'root:x:0:0:root:/:/bin/sh' 'nobody:x:65534:65534:nobody:/:/bin/false' > /etc/passwd || exit 1
fi
if [ ! -e /etc/group ]; then
    printf '%s\n' 'root:x:0:' 'nogroup:x:65534:' > /etc/group || exit 1
fi
echo "#### OS COMP TEST GROUP START ltp-${PWD##*/} ####"
while read -r name program args; do
    [ "$name" = "$program" ] && [ -z "$args" ] || continue
    case "$name" in
        access0[1-4]|chdir0[14]|chmod0[13567]|close0[12]|creat0[13459]|\
        dup0[1-6]|dup20[1-6]|fchmod0[1-6]|fstat0[23]|getcwd0[1-4]|\
        getegid0[12]|geteuid0[12]|getgid0[13]|getpid0[12]|getppid0[12]|getuid0[13]|lseek0[127]|lstat0[12]|\
        pread0[12]|pwrite0[12]|read0[123]|readv0[12]|rename0[13456]|\
        rmdir0[123]|stat0[123]|time01|times01|uname01|write01|writev01|\
        clock_getres01|clock_gettime0[12]|getgroups01|getpgid0[12]|getpgrp01|getsid0[12]|\
        fcntl0[1-5]|fsync0[12]|fdatasync0[12]|readlink0[12]|symlink0[123]|statfs0[12]|fstatfs0[12]) ;;
        *) continue ;;
    esac
    [ -x "$LTPROOT/testcases/bin/$program" ] || continue
    echo "RUN LTP CASE $name"
    "$LTPROOT/testcases/bin/$program" </dev/null
    code=$?
    # The release script uses this literal for every exit status.
    echo "FAIL LTP CASE $name : $code"
done < "$LTPROOT/runtest/syscalls"
echo "#### OS COMP TEST GROUP END ltp-${PWD##*/} ####"
