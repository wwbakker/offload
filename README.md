# offload

Run a command in a container, with the files of the project you are in, as if it ran here. Later: on whichever
of your machines has room.

```sh
offload run -- npm test
offload run --out coverage/ -- npm test
offload run --image docker.io/library/node:24 -- node --version
```

Say what your project runs in with an `offload.Dockerfile`, or an image and a setup command in `offload.toml`.
[DESIGN.md](DESIGN.md) says how, which files a job gets, and what is built so far: running on this machine.

## Build

Needs Rust, git, and Podman or Docker.

```sh
cargo install --path .
cargo test              # the tests in tests/ run real containers
cargo clippy --all-targets && cargo fmt --check
```
