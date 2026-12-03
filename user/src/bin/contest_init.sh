bb=$0
ltp_runner=$1
ltp_extra=$2
test -x "$bb" || exit 1

"$bb" mkdir -p /bin /lib /lib64 /var/tmp || exit 1
"$bb" --install -s /bin || exit 1
[ -e /bin/busybox ] || "$bb" ln -s "$bb" /bin/busybox || exit 1
[ -e /busybox ] || "$bb" ln -s "$bb" /busybox || exit 1

if [ -x /tmp/alphaos-mkfs-ext ]; then
    for utility in mkfs.ext3 mkfs.ext4; do
        [ -e "/bin/$utility" ] || "$bb" ln -s /tmp/alphaos-mkfs-ext "/bin/$utility"
    done
fi

# Install the ELF interpreter names used on the public disk.
arch=$ALPHAOS_ARCH
case "$arch" in
    riscv64)
        glibc_loader=ld-linux-riscv64-lp64d.so.1
        glibc_libdir=/lib
        [ ! -f /musl/lib/libc.so ] || "$bb" ln -sf /musl/lib/libc.so /lib/ld-musl-riscv64-sf.so.1 || exit 1
        [ ! -f /musl/lib/libc.so ] || "$bb" ln -sf /musl/lib/libc.so /lib/ld-musl-riscv64.so.1 || exit 1
        ;;
    loongarch64)
        glibc_loader=ld-linux-loongarch-lp64d.so.1
        glibc_libdir=/lib64
        [ ! -f /musl/lib/libc.so ] || "$bb" ln -sf /musl/lib/libc.so /lib/ld-musl-loongarch64-lp64d.so.1 || exit 1
        [ ! -f /musl/lib/libc.so ] || "$bb" ln -sf /musl/lib/libc.so /lib64/ld-musl-loongarch-lp64d.so.1 || exit 1
        ;;
    *)
        echo "[contest-init] unsupported architecture: $arch"
        exit 1
        ;;
esac
if [ -f "/glibc/lib/$glibc_loader" ]; then
    "$bb" ln -sf "/glibc/lib/$glibc_loader" "$glibc_libdir/$glibc_loader" || exit 1
fi

status=0
count=0
run_script() {
    count=$((count + 1))
    echo "[contest-init] running ${directory%/}/${script#./}"
    if [ "$script" = ./ltp_testcode.sh ] && [ -r ltp/runtest/syscalls ] &&
        { [ "$directory" = /musl ] || [ "$directory" = /glibc ]; }; then
        "$bb" sh -c "$ltp_runner" "$bb" "$ltp_extra" || status=1
        return
    fi
    if "$bb" sh "$script"; then
        :
    else
        code=$?
        echo "[contest-init] ${directory%/}/${script#./} exited $code"
        status=1
    fi
}

# Run the independent syscall batch before the long benchmarks.
# Keep all groups serial and let each guest program report its own results.
for group in basic busybox lua ltp libctest netperf iperf libcbench iozone lmbench unixbench cyclictest; do
    for directory in / /musl /glibc; do
        [ -d "$directory" ] || continue
        cd "$directory" || exit 1
        export PATH="${directory%/}:/bin:/usr/bin"
        export LD_LIBRARY_PATH="${directory%/}/lib"
        script="./${group}_testcode.sh"
        [ -f "$script" ] || continue
        run_script
    done
done
# Discover any extra scripts provided by the official disk as well.
for directory in / /musl /glibc; do
    [ -d "$directory" ] || continue
    cd "$directory" || exit 1
    export PATH="${directory%/}:/bin:/usr/bin"
    export LD_LIBRARY_PATH="${directory%/}/lib"
    for script in ./*_testcode.sh; do
        [ -f "$script" ] || continue
        case "${script#./}" in
            basic_*|busybox_*|lua_*|libctest_*|libcbench_*|netperf_*|iperf_*|iozone_*|lmbench_*|unixbench_*|cyclictest_*|ltp_*) continue ;;
        esac
        run_script
    done
done
echo "[contest-init] ran $count scripts"
[ "$count" -gt 0 ] || exit 1
exit "$status"
