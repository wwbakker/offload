# Design

`offload` runs a command in a container on one of your machines, with the files of the directory you are
in. You see its output live and get its exit code. Your own files are never changed.

It is for finite, heavy work: test suites, builds, checks. It knows nothing about the tools that call it.

## Model

```
job(files, command, needs) -> exit code, output, result files
```

1. A job sees the project's files as they were when it started.
2. What a job writes is its own, and is thrown away when it ends, except for the results you asked for.
3. A machine decides what it offers. It is never made to run more than that.
4. A lost job can be started again: it has changed nothing here.

`offload` never merges results into your source.

## Use

```sh
offload run -- npm test
offload run --on desk --out coverage/ -- npm test
offload run --image node:24 -- npm test     # without a config file
offload list
offload logs <job>                          # also picks a job up again after a lost connection
offload stop <job>
offload machines
```

- The exit code is the command's own. When `offload` itself fails, it is 125.
- Ctrl-C stops the job. A connection that drops does not.
- `--out` paths are relative to the project. They are copied to `.offload/<job>/` in the project, a
  directory that ignores itself in git, and never over your source.
- `--env NAME` passes a variable of yours to the job. No other variable is passed.

## Project config

`offload.toml`, in the project's root. Everything is optional, but a job needs an image from here or from
`--image`. Options on the command line go before the file.

```toml
image = "node:24"            # or: containerfile = "Dockerfile"
arch  = "amd64"              # only when the project needs one

[files]
include = [".env.test"]      # on top of what git sees
exclude = ["docs/"]

[setup]
run   = "npm ci"
files = ["package.json", "package-lock.json"]
```

### Files

A job gets what git sees: tracked files, and untracked files that are not ignored, uncommitted changes
included. Outside a git repository it gets every file.

Ignored files are left out, as they are mostly dependencies, build output and secrets. A project lists the
ones its jobs need under `include`. Each job says what was left out (`not included: .env, dist/`), so a
missing file is easy to explain.

### Setup

Setup gets the environment ready, and its result is reused by later jobs on that machine.

**It sees only the files it lists**, and runs again when one of them, the command or the image changes. A
file that was forgotten is then missing, which usually fails at once, rather than leaving an old environment
in use. A `containerfile` sees the same files.

## Layers

```
the job's writes    private, thrown away
source              put in when the job starts
setup               built once, shared by jobs
image
```

The image and setup are one Docker image, made from a generated Dockerfile, so Docker's own build cache
decides what is built again. The source is put in the container as it starts, over what setup left. It is
not part of an image, so images do not pile up with every edit. The project is at `/work` in every container,
so that jobs from different directories can share one setup.

Sending: the caller lists its files with their hashes, and the machine asks for those it does not have.
Files named under `include` can be secrets: they are not kept after the job.

## Machines

A machine that takes jobs has Docker and a small service:

```sh
offload serve --install
```

Its config is its own, in `~/.config/offload/machine.toml`:

```toml
slots  = 4
shared = true                    # false: only for jobs started on this machine
allow  = ["you@example.com"]     # who else may use it, besides its owner
```

### Finding them

`offload` reads the machines that are online from Tailscale, and asks each one on a fixed port what it offers.
One that does not answer takes no jobs. There is no list of machines to keep.

Tailscale is optional: without it, there is this machine.

### Who may use them

The service listens on a local socket and, when `shared`, on the machine's Tailscale address. It never
listens on another network. It asks Tailscale who a caller is, and lets in the devices of the machine's own
owner. A machine with a tag has no owner in Tailscale, so it lets in nobody until `allow` says who.

A caller can start, follow and stop its own jobs. It gets no shell and no access to Docker. A container is not
privileged and nothing of the machine is mounted in it.

### Choosing one

1. Keep the machines that fit: online, letting this caller in, and of the architecture that was asked for.
2. Of those with a free slot, take the least busy, by free slots and load. Prefer one that has the setup
   built already.
3. When none has a free slot, join the shortest queue. A machine starts its queue oldest first.

A job stays with the machine it was given to. When that machine is lost, the job has failed, and says so.

## Left out

- Workflows, schedules, and jobs that wait for other jobs.
- Moving a job that runs.
- Order or fairness between the queues of different machines.

## Limits

- **Linux containers only.** An iOS or macOS build does not fit. It needs a second way of running, directly
  on the machine and without these layers.
- **No extra services at first.** A test that needs a database cannot have one beside it yet. This is the
  first addition to make.
- **Build caches are thrown away** with the job's other writes (incremental compiler output, say). Naming
  caches to keep would make jobs influence each other.
- **Containers are not a strong boundary.** Let in only people you trust.
- **Architectures differ.** A Mac usually offers arm64, where results can differ from amd64.
- A file that is saved while the files are being listed can be in the job in either version.

## Alternatives

| Alternative | Why not |
| --- | --- |
| Kubernetes | The ideas are taken (needs, offers, filter and score). It is much to run for a few personal machines that sleep, and has no macOS nodes. |
| Nomad | Close, as it runs batch jobs. Sending files, setup and results would still be ours, beside servers to run. The job's definition does not say what runs it, so this can change. |
| Files read over the network (NFS) | One round trip per file is slow with many small files, the files change during the job, and the job hangs when the caller sleeps. |
| Live file sync | A job needs one moment, not every edit. |
| SSH in place of a service | Callers would get a shell and all of Docker, and a machine could not keep to its own slots. |

## Open questions

Each with what is recommended.

1. **Does a local job need the service too?** Yes: one way of running, and local jobs then count for the slots.
2. **Does a job get `.git`?** Not by default. Some tools read it, so a project can ask for it.
3. **Which language?** Go: one file to install on Linux and macOS, and Docker and Tailscale both have Go
   clients.
4. **How long are finished jobs and caches kept?** Results for a day. Caches up to a size, oldest out first.

## To verify

Nothing here has been tried yet. Before building on it:

- A job on another machine, with its setup there already, is faster than running it here, also with several
  at once.
- Putting the source in a container as it starts is fast enough for a project of tens of thousands of files.
- The service can tell who calls through Tailscale on Linux and on macOS.
- A job survives the caller's connection dropping, and its output can be picked up from where it was.
