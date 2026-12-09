// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

// musl's own allocator made a first `trail sync` about 1.5x slower than the glibc build on the
// same runner; mimalloc brings the musl build within about 6% of it. glibc and macOS keep the
// system allocator. `tools/time-sync.py` measures this in CI.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    std::process::exit(vapor_trail::cli::main(std::env::args_os()));
}
