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
- Ctrl-C stops the job, and a second one does not wait for it to end by itself. A connection that drops does not
  stop it.
- `logs` shows a job from its start, and ends as `run` would have: with its results and its exit code.
- A command that is not there gives exit code 1 with Podman, not a shell's 127.
- `--out` paths are relative to the project. They are copied to `.offload/<job>/` in the project, a
  directory that ignores itself in git, and never over your source.
- `--env NAME` passes a variable of yours to the job, and `--env NAME=value` one with a value of its own. No other variable is passed.

## Project config

A project says what its jobs run in, in one of two ways. Everything else is optional, and options on the
command line go before the file.

**A Dockerfile**, for anything a project needs:

```dockerfile
# offload.Dockerfile
FROM node:24
RUN apt-get update && apt-get install -y chromium
WORKDIR /work
COPY package.json package-lock.json ./
RUN npm ci
```

A file of this name in the project's root is found by itself, so a project needs nothing else. The project's own
`Dockerfile` is not used unless it is named: it is mostly for shipping the project, not for testing it.

**An image and a setup command**, for the simple case, in `offload.toml`:

```toml
image = "node:24"            # or: dockerfile = "docker/test.Dockerfile"
arch  = "amd64"              # only when the project needs one

[setup]                      # with image only
run   = "npm ci"
files = ["package.json", "package-lock.json"]

[files]
include = [".env.test"]
exclude = ["docs/"]
```

This is short for a Dockerfile that copies those files and runs that command. There is one way of working under it.

### Files

A job gets the files git tracks, and new files that are not ignored, uncommitted changes included. Left out are:

- files git ignores: mostly dependencies, build output and secrets;
- new files and folders whose name starts with a dot, which may be secrets nobody ignored yet. A new file in a
  hidden folder that git already tracks something in does go;
- `.git` itself. Tests that ask git about the project need `include = [".git"]`.

A hidden file that git tracks does go: it is often a tool's settings (`.prettierrc.json`, `.npmrc`), and
without it a check answers differently than here.

Outside a git repository a job gets every file that is not hidden. `include` adds files and `exclude` takes them
away. Each job says what was left out (`not included: .env, dist/`), so a missing file is easy to explain.

### When the environment is built again

Docker decides, by its build cache: a step runs again when the files it copies, or a step before it, changed. So
**copy only what a step needs**, before running it. A file that was forgotten is then missing, which usually fails
at once, rather than leaving an old environment in use.

Jobs that start together and need the same environment wait for one build of it, also from different checkouts.

The build sees the files a job gets, except those under `include`: a secret must not end up in an image.

## Layers

```
the job's writes    private, thrown away
source              put in when the job starts
environment         the Dockerfile's image: built once, shared by jobs
```

The source is put in the container as it starts, in the image's `WORKDIR` (`/work` when it has none), over what
the build left there. It is not part of an image, so images do not pile up with every edit, and jobs from
different directories share one environment.

Sending: the caller lists its files with their hashes, and the machine asks for those it does not have.
Files named under `include` can be secrets: they are not kept after the job.

## Machines

A machine that takes jobs has Podman or Docker, and a small service. Podman is tried first: it needs no root, so
a user of it has no more than their own rights. `OFFLOAD_RUNTIME` names another program.

A job starts the service when there is none, and a newer `offload` replaces an older service that has nothing to do.
A service started this way can end together with the terminal it was started from. `offload serve
--install` runs it from login on, by systemd on Linux and launchd on macOS, and starts it again after a crash.
`offload serve --uninstall` undoes that.

What is installed is then the service, whichever `offload` asks. After an update in the same place, the next job
restarts it with the new program, when it has nothing to do. It keeps the `PATH` it was installed with, to find
`podman`: install it again when that changes. On Linux, `loginctl enable-linger` has it run before anybody logs in.

To stop a job while its environment is built, `offload` ends the step that runs, so that the build fails and cleans up
by itself. Podman that is told to end would leave the step running. The step is found by a host name that only this
build was given; on macOS, `podman machine ssh` looks for it in the virtual machine. A build that is at no step for 10 seconds, or is
stopped twice, is told to end after all, and can then leave a container that `podman ps --external` shows.

When the service ends, its jobs end. After a crash, the next service removes the containers that were left, and says
that those jobs are lost.

Its config is its own, in `~/.config/offload/machine.toml`:

```toml
slots  = 4                       # how many jobs at once; without it, a quarter of the processor's threads
shared = true                    # take jobs of other machines; without it, only those started here
allow  = ["you@example.com"]     # who else may give it jobs, besides its owner: a login name, or a tag
use    = ["build-server"]        # machines to give jobs to that are not your own
```

### Finding them

`offload` reads the machines that are online from Tailscale, and asks each one on port 7664 what it offers. One that
does not answer takes no jobs. There is no list of machines to keep. `offload machines` shows what they say.

Only **your own** machines are given work by themselves: a job has your source, and anybody who shares a machine with
you could offer to run it. Another one has to be named, with `--on` or under `use`.

Tailscale is optional: without it, there is this machine. A job here goes through the same service, in the same
container, and counts for the same slots, so a caller need not know where a job runs. A machine with `slots = 0`
gives work and takes none.

### Who may use them

The service listens on a local socket and, when `shared`, on the machine's Tailscale address. It never
listens on another network. Before it reads anything it asks Tailscale who calls, and lets in the devices of the
machine's own owner. A machine with a tag has no owner in Tailscale, so it lets in nobody until `allow` says who.

The owner of a machine sees and stops all its jobs, from any of their devices. Somebody else only their own, and is
not told that there are others. Nobody gets a shell or access to Podman. A container is not privileged and nothing of
the machine is mounted in it.

### Choosing one

1. Keep the machines that fit: they answer, can run containers, have slots, and are of the architecture that the
   project asks for, if it does. **Without `arch`, a job can run on another one than the last time.**
2. Of those with a free slot, prefer in this order: one that is not overloaded by other work than
   jobs, one that had the
   environment before, the least busy, and this one.
3. When none has a free slot, join the shortest queue. A machine starts its queue oldest first.
4. When none fits, it is run here, which says what is wrong or can do it after all: Podman can run another
   architecture, slowly.

Jobs that are started together on one machine choose one after another, so that each counts the ones before it. Two
that are started on different machines at the very same moment can choose the same slot. One of them then waits.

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
- **An environment can be built once more than needed.** When different environments that begin the same are first
  built at the same moment, Podman has their common part twice, and builds what follows it again the next time.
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

## How long things are kept

What a job said, and its results: a day after it ended. Its files: until it ends. Files that can be sent again are
kept up to 2 GB and environments up to 30 GB, the longest unused out first. Only environments that `offload` built
are ever removed.

## Language

[Blood](https://github.com/anomalyco/blood), after a first version in Rust: strict types, one small file to install, and
a quick start. What a function touches (files, the network, other programs, the clock) is in its type, and what must be
closed or ended cannot be forgotten. It is a very young language, so its version is pinned in `package.blood`.

- Docker and Tailscale are used through their own command lines, which are the same on Linux and macOS.
- Data and rules are kept apart from what does something: which files go, which machine is chosen and what
  the Dockerfile says are pure functions, tested without Docker or a network.
- States and failures are types (`enum`, `fails`), so the compiler says which one was not handled.
- A mistake that traps, such as an index that is not there, ends the whole service and not only one job. So what a
  caller, a file or another program says is checked before it is used, and `src/callers_tests.blood` says all kinds of
  nonsense to a service, which must still answer.
- What a caller and a service say to each other, and what is on disk, is as the Rust version had it: either can take the
  place of the other.

## Built so far

All of the above, for Linux and macOS. The Rust version was tried between a Linux machine of 16 threads and a Mac of 8
(arm64) in one home network, both with Podman, and all but the last paragraph was measured with it. The Mac takes 0.8 s
for the smallest job.

The version in Blood passes its tests on both, a service that is installed with `systemd` or `launchd` included. The Mac ran jobs
for the Linux machine with it, given by either version: output, exit code, results and Ctrl-C are as they are here.

Tried with the unit tests of a project of 1,500 files (3,207 tests), which use all threads by themselves:

| | Time |
| --- | --- |
| Once, directly | 43 s |
| Once, in 4 or 7 parts over both machines | 43 s |
| Once, in 4 parts on the Linux machine | 76 s |
| Once, in 3 parts on the Mac | 43 s |
| Twice at the same time, directly | 85 s |
| Twice at the same time, with `offload` | 61 s: 38 to 45 s here, 61 s on the Mac |

So **it helps when there is more work than one machine keeps up with**, and not for one run that fills a machine and is
done in a minute. Parts on one machine only get in each other's way. Each is one or two measurements.

What `offload` adds to a job there is 4 s on the Linux machine and 5.5 s on the Mac, when its environment was built
before. Almost 3 of them are Podman finding that nothing is to be built: it opens each base image and looks at what the
steps copy.

Through the service, a job in a small image takes 0.46 s, starting the service included. With 20,000 small files
it takes 3.5 s, most of it for Podman to put them in the container, and with one file of 300 MB it takes 2 s. The service
itself uses 5 MB. The Rust version did the same on that machine, but for the big file, which took it 1.6 s.

## To verify

Not tried yet:

- A job goes on when the network drops, as it does now when its caller is killed.
