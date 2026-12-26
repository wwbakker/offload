# offload

Run a command in a container, with the files of the project you are in, as if it ran here, on whichever of your
machines has room.

```sh
offload run -- npm test
offload run --out coverage/ -- npm test
offload run --image docker.io/library/node:24 -- node --version
offload run --on desk -- npm test
offload machines        # which there are, and how busy
offload list
offload logs <job>      # also after the terminal it ran in is gone
offload stop <job>
offload serve --install # have the service run from login on, instead of from the first job
```

Say what your project runs in with an `offload.Dockerfile`, or an image and a setup command in `offload.toml`.
[DESIGN.md](DESIGN.md) says how, which files a job gets, and what is built so far.

At most a few jobs run at once, and the others wait. `slots = 4` in `~/.config/offload/machine.toml` says how many.

## Several machines

They find each other through [Tailscale](https://tailscale.com). On a machine that takes jobs of your others, put this in
`~/.config/offload/machine.toml`, and have the service run from login on:

```toml
shared = true
```

```sh
offload serve --install
```

Nothing is needed on a machine that only gives jobs. A project whose results depend on the processor says so in
`offload.toml`, with `arch = "amd64"` or `arch = "arm64"`.

## Who can run what

A shared machine runs what it is sent, by whoever it lets in: the devices of its own owner, as Tailscale knows them, and
who is named under `allow`. The commands run in containers, without privileges and with nothing of the machine mounted,
but **a container is not a strong boundary: let in only people you trust**. The other way around, your jobs go by themselves
only to machines of your own, since they have your source.

## Build

Needs [Blood](https://github.com/anomalyco/blood) 0.0.23, git, and Podman or Docker. It runs on Linux (arm64, or x86-64
with AVX2), and on macOS 15 or newer on Apple silicon.

```sh
blood build --release                      # makes ./offload
install -d ~/.local/bin && install offload ~/.local/bin/
blood check && blood lint
blood test                                 # runs ./offload with real containers
blood test --skip-tag containers           # those that need no Podman or Docker
OFFLOAD_TEST_INSTALL=1 blood test --tag installs # installs a service for a moment, under a name of its own
```

## License

[MIT](LICENSE)
