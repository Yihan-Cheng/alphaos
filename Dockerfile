# Development recipe; container build and regional judge equivalence are unverified.
FROM ubuntu:24.04
ARG RUST_VERSION=nightly-2025-01-18
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl build-essential git python3 clang libclang-dev cmake \
    qemu-system-misc opensbi e2fsprogs && rm -rf /var/lib/apt/lists/*
ENV CARGO_HOME=/opt/cargo RUSTUP_HOME=/opt/rustup
ENV PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh \
    && sh /tmp/rustup.sh -y --profile minimal --default-toolchain ${RUST_VERSION} \
    && rustup target add --toolchain ${RUST_VERSION} riscv64gc-unknown-none-elf loongarch64-unknown-none \
    && rustup component add --toolchain ${RUST_VERSION} rust-src llvm-tools \
    && cargo install --version 0.2.0 --locked cargo-binutils \
    && rm /tmp/rustup.sh
WORKDIR /work
COPY . .
CMD ["make", "all"]
