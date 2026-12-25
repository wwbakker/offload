# offload

Run a command in a container, with the files of the project you are in, as if it ran here. Later: on whichever
of your machines has room.

```sh
offload run -- npm test
offload run --out coverage/ -- npm test
offload run --image docker.io/library/node:24 -- node --version
offload list
offload logs <job>      # also after the terminal it ran in is gone
offload stop <job>
offload serve --install # have the service run from login on, instead of from the first job
```

Say what your project runs in with an `offload.Dockerfile`, or an image and a setup command in `offload.toml`.
[DESIGN.md](DESIGN.md) says how, which files a job gets, and what is built so far: running on this machine.

At most a few jobs run at once, and the others wait. `slots = 4` in `~/.config/offload/machine.toml` says how many.

## Build

Needs Rust, git, and Podman or Docker. It runs on Linux and macOS.

```sh
cargo install --path .
cargo test              # the tests in tests/ run real containers
cargo test -- --ignored # also installs a service for a moment, under a name of its own
cargo clippy --all-targets && cargo fmt --check
```
