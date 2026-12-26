bb=$0
mode=$1
directory=$2
ltp_runner=$3
ltp_extra=$4
musl_runtime=$5
test -x "$bb" || exit 1

if [ "$mode" = setup ]; then
    "$bb" mkdir -p /bin /lib /lib64 /var/tmp || exit 1
    "$bb" --install -s /bin || exit 1
    [ -e /bin/busybox ] || "$bb" ln -s "$bb" /bin/busybox || exit 1
    [ -e /busybox ] || "$bb" ln -s "$bb" /busybox || exit 1

    if [ -x /tmp/alphaos-mkfs-ext ]; then
        for utility in mkfs.ext3 mkfs.ext4; do
            [ -e "/bin/$utility" ] || "$bb" ln -s /tmp/alphaos-mkfs-ext "/bin/$utility"
        done
    fi

    # Provide standard protocol names for libc getprotobyname(3) on
    # minimal images. Leave any supplied database intact.
    if [ ! -e /etc/protocols ] && "$bb" mkdir -p /etc; then
        printf '%s\n' 'ip 0 IP' 'icmp 1 ICMP' 'tcp 6 TCP' 'udp 17 UDP' \
            'ipv6 41 IPv6' 'ipv6-icmp 58 ICMPv6' 'sctp 132 SCTP' > /etc/protocols
    fi

    # Install the ELF interpreter names used on the public disk.
    arch=$ALPHAOS_ARCH
    case "$arch" in
        riscv64)
            glibc_loader=ld-linux-riscv64-lp64d.so.1
            glibc_libdir=/lib
            [ ! -f "$musl_runtime" ] || "$bb" ln -sf "$musl_runtime" /lib/ld-musl-riscv64-sf.so.1 || exit 1
            [ ! -f /musl/lib/libc.so ] || "$bb" ln -sf /musl/lib/libc.so /lib/ld-musl-riscv64.so.1 || exit 1
            ;;
        loongarch64)
            glibc_loader=ld-linux-loongarch-lp64d.so.1
            glibc_libdir=/lib64
            [ ! -f "$musl_runtime" ] || "$bb" ln -sf "$musl_runtime" /lib/ld-musl-loongarch64-lp64d.so.1 || exit 1
            [ ! -f "$musl_runtime" ] || "$bb" ln -sf "$musl_runtime" /lib64/ld-musl-loongarch-lp64d.so.1 || exit 1
            ;;
        *)
            echo "[contest-init] unsupported architecture: $arch"
            exit 1
            ;;
    esac
    if [ -f "/glibc/lib/$glibc_loader" ]; then
        "$bb" ln -sf "/glibc/lib/$glibc_loader" "$glibc_libdir/$glibc_loader" || exit 1
    fi
    exit 0
fi

[ -d "$directory" ] || exit 0
cd "$directory" || exit 1
export PATH="${directory%/}:/bin:/usr/bin"
export LD_LIBRARY_PATH="${directory%/}/lib"

# Single-core runtime defaults. One glibc arena avoids competing heaps.
# Cache at most 3072 chunks per class (up to 1024 B). Reuse idle stack mappings
# across bursts of threads (virtual address cap, not eager allocation).
# Let the arena coalesce small frees once the thread cache is full.
# Reserve 2 MiB of extra space on heap growth and trim when its free end reaches 4 MiB.
# Respect explicit allocator settings from the caller.
if [ -z "${GLIBC_TUNABLES+x}" ]; then
    export GLIBC_TUNABLES=glibc.malloc.arena_max=1:glibc.malloc.tcache_count=3072:glibc.malloc.tcache_max=1024:glibc.malloc.top_pad=2097152:glibc.malloc.trim_threshold=4194304:glibc.malloc.mxfast=0:glibc.pthread.stack_cache_size=1073741824
fi

# Provide the four missing scheduler syscalls to all LA64 musl dynamic programs.
if [ "$musl_runtime" = /musl/lib/libc.so ] && [ "$ALPHAOS_ARCH" = loongarch64 ] &&
    [ "$directory" = /musl ] && [ -f /tmp/libalpha_sched.so ]; then
    export LD_PRELOAD=/tmp/libalpha_sched.so
fi

status=0
run_script() {
    echo "[contest-init] running ${directory%/}/${script#./}"
    if [ "$script" = ./ltp_testcode.sh ] && [ -r ltp/runtest/syscalls ] &&
        { [ "$directory" = /musl ] || [ "$directory" = /glibc ]; }; then
        "$bb" sh -c "$ltp_runner" "$bb" "$ltp_extra" || status=1
    elif "$bb" sh "$script"; then
        :
    else
        code=$?
        echo "[contest-init] ${directory%/}/${script#./} exited $code"
        status=1
    fi
    "$bb" rm -rf /var/tmp/* /tmp/LTP_* 2>/dev/null || true
}

if [ "$mode" = extra ]; then
    for script in ./*_testcode.sh; do
        [ -f "$script" ] || continue
        case "${script#./}" in
            basic_*|busybox_*|lua_*|libctest_*|libcbench_*|netperf_*|iperf_*|iozone_*|lmbench_*|unixbench_*|cyclictest_*|ltp_*) continue ;;
        esac
        run_script
    done
    exit "$status"
fi

script="./${mode}_testcode.sh"
[ -f "$script" ] || exit 0
run_script
exit "$status"
