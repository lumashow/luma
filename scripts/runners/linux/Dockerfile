# The Linux build box: what `scripts/runners/box` runs commands in.
#
# Ubuntu 22.04 because glibc only runs forward: a binary built here runs on
# every distribution with glibc 2.35 or newer.
FROM docker.io/library/ubuntu:22.04

# The -dev libraries are what the app links against (scripts/setup looks for
# the same ones); the rest is what the
# build, its tests and scripts/release/bundle-linux call.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl file git git-lfs pkg-config python3 rsync tini \
        libasound2-dev libclang-dev libfontconfig1-dev libssl-dev libvulkan-dev \
        libwayland-dev libx11-xcb-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-x11-dev \
    && rm -rf /var/lib/apt/lists/*

# rustup alone. The toolchain is the one rust-toolchain.toml pins, which
# rustup installs into the box's cache the first time cargo runs.
RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
    | CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/tmp/rustup sh -s -- -y --no-modify-path --default-toolchain none \
    && rm -rf /tmp/rustup
ENV PATH=/usr/local/cargo/bin:$PATH

# tini reaps the build's children and passes the runner's cancel signal on.
# nice lets a build give way to whatever else its machine is doing.
ENTRYPOINT ["tini", "--", "nice"]
