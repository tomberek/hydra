# hydra-lite

`hydra-lite` runs one batch of Nix builds. The tool starts an ephemeral
PostgreSQL database and a `hydra-queue-runner` process. It then submits
the given builds and waits for the queue to drain. Remote `hydra-builder`
instances can join the batch at any time, even after it starts. When the
batch finishes, the tool removes the database and stops the queue runner.

## Requirements

`hydra-lite` needs these programs, either on its `PATH` or at the paths
its flags give:

- `hydra-queue-runner`
- `postgresql` (`initdb`, `pg_ctl`, `createdb`)
- `nix-eval-jobs` (needed only with `--eval`)
- `nix`, through the `HYDRA_PROGRAM_NIX` environment variable

The Nix daemon must run on the machine. `hydra-lite` sets
`NIX_REMOTE=daemon` for the queue runner it starts.

## Usage

Submit a list of `.drv` paths (Nix derivation files):

```
hydra-lite /nix/store/abc-foo.drv /nix/store/def-bar.drv
```

Submit a large batch from a file, with one `.drv` path per line:

```
hydra-lite --drv-file batch.txt
```

Evaluate a flake (a Nix project with a locked set of inputs) and submit
each job as `nix-eval-jobs` finds it:

```
hydra-lite --eval .
```

You can combine direct `.drv` arguments with `--eval`. `hydra-lite`
submits the direct arguments first. It then streams jobs from the
evaluation as they arrive.

## Builders

`hydra-lite` prints the gRPC address of the queue runner on startup. Run
`hydra-builder` against that address to join the batch:

```
HYDRA_PROGRAM_NIX=$(command -v nix) NIX_REMOTE=daemon \
  hydra-builder --gateway-endpoint http://127.0.0.1:PORT
```

A builder can join before the batch starts, during the batch, or after
some builds already finish.

## Network exposure

By default, the queue runner binds its gRPC port to loopback only, so
only this machine can reach it. Pass `--grpc-bind-all` to bind on all
interfaces instead, so a builder on another machine can connect.

If you pass `--grpc-bind-all`, read this warning first: `hydra-lite` sets
up no authentication for the queue runner. Any machine that can reach the
port can join as a builder and report arbitrary build results. Pass
`--grpc-bind-all` only on a network you trust.

If you set the `PORT` environment variable, it picks the port number. It
does not change the bind address on its own. Combine `PORT` with
`--grpc-bind-all` for a predictable, externally reachable port.

## Flags

- `--drv-file <path>`: a file with one `.drv` path per line.
- `--eval <flake-ref>`: a flake reference to evaluate with `nix-eval-jobs`.
- `--queue-runner-bin <path>`: the path to the `hydra-queue-runner` binary.
  The `HYDRA_LITE_QUEUE_RUNNER_BIN` environment variable sets the default.
- `--nix-eval-jobs-bin <path>`: the path to the `nix-eval-jobs` binary.
  The `HYDRA_LITE_NIX_EVAL_JOBS_BIN` environment variable sets the default.
- `--poll-interval-ms <n>`: how often the tool polls for queue drain, in
  milliseconds. The default is 500.
- `--ready-timeout-secs <n>`: how long the tool waits for the queue
  runner to answer, in seconds. The default is 30.
- `--drain-timeout-secs <n>`: how long the tool waits for the batch to
  finish, in seconds. The default is 3600.
- `--heartbeat-interval-secs <n>`: how often the tool prints a progress
  summary, in seconds. The default is 5.
- `--verbose`: print the queue runner's own logs to the terminal, instead
  of a log file in the work directory.
- `--no-log-stream`: do not stream each build's log. Print only start and
  finish lines.
- `--grpc-port <port>` (or the `PORT` environment variable): the port
  number for the gRPC server.
- `--grpc-bind-all`: bind the gRPC server on all interfaces. Read the
  Network exposure section before you pass this flag.

## Exit status

When every submitted build succeeds, `hydra-lite` exits 0. When a build
fails, or when something interrupts the tool, it exits 1.

## Building

Build the wrapped binary with Nix:

```
nix build .#hydra-lite
```

The wrapped binary carries `postgresql`, `nix`, `nix-eval-jobs`, and
`hydra-builder` on its `PATH`. It runs outside a Nix development shell.
