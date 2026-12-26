# molar_vis project rules

Use the shared Cargo target configured in `~/.cargo/config.toml` for builds,
checks and tests. On this machine it is `/home/semen/.cargo-target`. Keep that
target when the sandbox requires write access. After desktop code changes,
run `cargo build -p molar_vis` with the default development profile and features
so that `cargo run -p molar_vis -- tests/2lao.pdb` can reuse the executable.
Keep temporary render captures and benchmark output in the same configured
target directory. Do not create a separate project-local target for them.

Every custom color control must use the shared color picker with the active
discrete palette. Follow the [color picker convention](docs/CONVENTIONS.md#custom-colors).
