# AlphaOS development image; NOT a claim of matching the regional judge image.
FROM ubuntu:24.04
ARG RUST_VERSION=1.98.1
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl build-essential git python3 qemu-system-misc opensbi \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_HOME=/opt/cargo RUSTUP_HOME=/opt/rustup
ENV PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh \
    && sh /tmp/rustup.sh -y --profile minimal --default-toolchain ${RUST_VERSION} \
    && rustup target add riscv64gc-unknown-none-elf \
    && rm /tmp/rustup.sh
WORKDIR /work
COPY . .
CMD ["make", "all"]
