# Probe a service across hosts

[`service-probe-guest.sh`](service-probe-guest.sh) probes one two-replica
Canaveral service from inside a client task's network namespace on one
cluster guest, while replica 0 runs on one host and replica 1 on another.
It asks the client's own project resolver for the service and replica
names and fetches both replicas over HTTP. It prints one bounded JSON
record per sample with guest boot-time and wall-clock stamps. It takes one
sample, or keeps sampling on a fixed schedule through a 10 s or 40 s
interruption. It is lab-only and read-only. The narrower
[`project-probe.sh`](project-probe.sh) asks one `.cnv` name for one fixed
address.

## Run it

Run it as root in the guest that runs the client, through the lab harness
with the same `CANAVERAL_LAB_HOME` and `CANAVERAL_LAB_PROFILE=cluster` as
the [cluster recipe](cluster.md):

```sh
set -euo pipefail
GUEST=cvl-lab-c2
probe() {
  tools/lab/lab run "$GUEST" --root -- bash -s -- \
    "$GUEST" "org-${ORG//-/}" "$CLIENT_TASK" "$SERVICE" "$ADDRESS0" "$ADDRESS1" "$LOCAL" "$@" \
    < tools/lab/service-probe-guest.sh
}
EVIDENCE=$(mktemp -d "$PWD/service-probe.XXXXXX")
set -o noclobber
probe --label once > "$EVIDENCE/once.jsonl"
probe --set rapid --samples 400 --interval-ms 250 --timeout-ms 200 --http remote \
  --label cut-40s > "$EVIDENCE/cut-40s.jsonl"
```

| Argument | Meaning |
| --- | --- |
| `GUEST` | The `cvl-lab-*` guest the command runs in. It must match the guest's `lima-GUEST` hostname. A `cnv-lab-*` guest from before D125 is refused; probe it with the checkout that created it. |
| `NAMESPACE` | The organisation's containerd namespace, `org-` and the organisation UUID without hyphens. |
| `TASK` | The client's running containerd task ID from `ctr --namespace NAMESPACE tasks list` on the private socket. Keep the prefix (`cvl-` or `cnv-`) and all 64 lower-case hex digits. A replica task or a separate client task both work. |
| `SERVICE` | The service UUID. |
| `ADDRESS0`, `ADDRESS1` | The project addresses of replicas 0 and 1, private IPv4 only. Map each replica's permit to its host by the `<permit>-intent.json` file in that host's executor queue. |
| `LOCAL` | `0` or `1`, the replica on `GUEST`. |

| Option | Default | Limit |
| --- | --- | --- |
| `--samples N` | 1 | 1–14400, at most one hour in all |
| `--interval-ms N` | 1000 | 100–60000 |
| `--set full\|rapid` | `full` | 9 or 4 queries a sample, at most 24 queries a second |
| `--timeout-ms N` | 1000 | 100–5000, and at most the interval when sampling more than once |
| `--http both\|remote\|none` | `both` | |
| `--http-path PATH` | `/` | a plain absolute path |
| `--uid N` | 65534 | 1–65534; never root |
| `--label TEXT` | `probe` | 1–32 of `[a-z0-9-]` |
| `--socket PATH`, `--ctr PATH` | the guest's private containerd socket and `ctr` | absolute |

The resolver drops a source's UDP queries above 32 a second, so the probe
refuses a set and interval above 24 a second: the full set needs at least
375 ms, the rapid set 167 ms. The client task shares that budget, so run
one probe per client at a time and keep the client's own DNS traffic low.

For an interruption, start sampling at least 10 seconds before the cut and
keep going at least 30 seconds after it heals: about 60 seconds for a
10 s cut and 100 seconds for a 40 s cut. At 250 ms that is 240 or 400
samples.

## What it checks

| Check | Question | Pass |
| --- | --- | --- |
| `service.cvl`, `service.cnv` | A `svc-SERVICE` | NOERROR with exactly the local then the remote address, every TTL 0 |
| `ordinal0.cvl`, `ordinal1.cvl`, `ordinal0.cnv`, `ordinal1.cnv` | A `svc-SERVICE-0`, `-1` | NOERROR with that replica's address only, TTL 0 |
| `aaaa.cvl` | AAAA `svc-SERVICE.cvl` | NOERROR with no records |
| `bad-label.cvl` | A `svc-SERVICE-01.cvl` | NXDOMAIN: outside the name grammar |
| `unknown.cvl` | A `svc-SERVICE-31.cvl` | SERVFAIL: well formed, with no replica |
| `http.local`, `http.remote` | `GET PATH` on TCP 8080 of each address | status 200 |

The rapid set keeps `service.cvl`, `service.cnv`, `ordinal0.cvl` and
`ordinal1.cvl`. The expectations follow
[client resolution](../../src/core/networking/workloads/guide.md#client-resolution).
Each DNS record keeps the response code by name (`RCODE<n>` for a code
without one), or `timeout`, `unreachable`, `error` or `malformed`, the
flags, up to eight answers with their TTLs, the answer count and the
reasons a check failed, such as `missing_remote`, `remote_first`,
`ttl_nonzero` or `status`. Each HTTP record keeps the outcome
(`response`, `timeout`, `timeout_after_connect`, `refused`, `unreachable`,
`reset`, `error` or `malformed`), the status code, the byte count up to
64 KiB and the timings. A query gets one attempt and no retry. A reply to
another ID is counted as a stray and ignored.

The server should serve a harmless public page, such as the BusyBox
`httpd -f -p 8080` of the [upgrade rehearsal](service-upgrade.md) with a
path of your choice.

## Records

Standard output is one JSON object per line, schema
`canaveral-lab-service-probe/v1`:

- `start`: the plan, the checks, the HTTP targets, the client identity
  (namespace, task, PID, start ticks, network namespace inode, cgroup,
  address, resolver, search list), whether each replica address belongs to
  a task on this guest (`locality_matches`), Node's version and the
  client's UID.
- `sample`, one per sample: `seq`, the schedule `slot`, `boot_id`,
  `boottime_ns` (CLOCK_BOOTTIME in the 10 ms steps of `/proc/uptime`),
  `realtime_ns`, `monotonic_ns`, whether the client task still runs with the
  same start time, the verdict, the failed check IDs, and the DNS and HTTP
  records.
- `summary`: planned slots, samples taken, slots skipped by an overrun,
  failed samples, samples with the client gone, whether a signal stopped the
  run, the longest failed run with its boot-time and wall-clock bounds, and
  for each check its pass and fail counts, its status histogram and its own
  longest failed run.
- `refused`: the stage (`usage`, `guard`, `identity` or `namespace`) and
  the reason, with the same stamps, when the probe refuses before sampling.

Exit 0 when every planned sample passed, 1 when a check failed, 2 on a
usage error, 3 when the run was incomplete (interrupted or slots skipped,
with no failure) and 4 when refused. Keep the file whatever the exit code.

## Analyse an interruption

[`service-probe-analyze.mjs`](service-probe-analyze.mjs) reads one probe
file, full or rapid set, offline on the Mac and prints one JSON report,
schema `canaveral-lab-service-probe-analysis/v1`. It covers the controlled
10 s and 40 s cuts healed by normal cleanup. Give it the outage start (the
cut) and end (the cleanup's heal) as recorded on the probe guest's own boot
clock, `CLOCK_BOOTTIME` in nanoseconds, with that guest's boot ID.
Bracket the rule installation and removal on the guest itself. Record
`/proc/sys/kernel/random/boot_id` and read the boot clock immediately
before and after each operation in the same guest process. Use the reading
after the cut took effect for `CUT_NS` and the one before requesting the
heal for `HEAL_NS`. Confirm that neither a timeout nor a competing heal
ended the cut earlier. If using `/proc/uptime`, round the former up by
10 ms and use the latter as read. Allow for that rounding when scheduling
the cut. Keep the two outer readings too. The analyser treats the supplied
instants as exact and cannot include the rule-change delays in its bounds.
Exclude samples overlapping either operation before drawing conclusions
about the baseline or recovery.

```sh
node tools/lab/service-probe-analyze.mjs "$EVIDENCE/cut-40s.jsonl" \
  --boot-id "$BOOT_ID" --outage-start-ns "$CUT_NS" --outage-end-ns "$HEAL_NS" \
  --cut 40s --guest "$GUEST" > "$EVIDENCE/cut-40s.analysis.json"
```

`--guest` is optional and only checked against the start record; any guest
name is accepted. The window must end after it starts and last at least the
named cut; `beyond_cut_ms` reports the rest without judging it.

The analyser refuses invalid evidence (exit 3, `status: invalid`). Every
line must be a probe record (except a truncated final line with no newline).
The start record must match the plan, including each expected DNS status.
Sample and slot numbers must increase, the boot and label must stay the
same, and the results and summary must agree with the checks. The boot
clock may not run behind the monotonic clock. A probe `refused` record
gives `status: probe_refused`, also exit 3.

`complete` means there were no evidence or coverage findings (exit 0).
Any finding makes it false (exit 1). The individual service results are
reported separately.

| Finding | Meaning |
| --- | --- |
| `truncated_last_line` | The last line was cut off mid-write; it is ignored. |
| `summary_missing`, `run_interrupted`, `run_aborted` | The run ended early or without its summary. |
| `locality_mismatch` | The declared local replica was not seen on the guest. |
| `slots_skipped`, `unsampled_tail` | Planned slots with no sample. Nothing is known of them. |
| `samples_late`, `samples_overran` | A sample began a whole interval after its slot, or took longer than the interval. |
| `boot_clock_jump` | The boot clock ran more than two 10 ms steps ahead of the monotonic clock, as a suspended guest does. |
| `client_changed` | The client task was gone or replaced in those samples. |
| `no_baseline_coverage`, `no_during_coverage`, `no_after_coverage` | No sample lies wholly in that window. |
| `baseline_short`, `after_short` | Sampling began less than 10 s before the outage or ended less than 30 s after it, against the run guidance above. |

A sample's work happened somewhere between its boot stamp and the stamp
plus one 10 ms step and its elapsed time. The probe starts the timer before
reading the clock and checking the client, and rounds elapsed time up to a
whole microsecond. A sample lies in `baseline` when
all of that is before the outage start, in `during` when all of it is inside
the window and in `after` when it starts at or after the end; one that
crosses a boundary is counted in `edge_start` or `edge_end` and nowhere else.
Each window counts samples, failed samples and samples whose:

- successful NOERROR reply lacked the local address (`local_name_lost`)
  or the remote one (`remote_answer_lost`) on a service or ordinal check.
  A SERVFAIL or NXDOMAIN cannot establish either omission.
- query got no answer (`resolver_silent`) or a transport error
  (`dns_transport`), which is not the same as an unexpected `servfail`;
- HTTP fetch got no response (`http_local_unreachable`,
  `http_remote_unreachable`) or a status other than 200 (`http_status`).

Each check also gets its failures per window by class: `silent`,
`transport`, `malformed`, `servfail`, `nxdomain`, `rcode`, `lost_local`,
`lost_remote`, `no_address` or `wrong_answer` for DNS, and
`connect_timeout`, `stalled`, `refused`, `unreachable`, `reset`, `error`,
`malformed` or `status` for HTTP. For each check it gives the first failure
not wholly before the outage start (which can continue a baseline failure),
the first pass after it with bounds from the
last failing sample to the end of the passing one, the failures after that
recovery, whether the run ended failing, and the longest run of failing
samples. That run has a lower bound (from the end of its first failing
sample to the start of its last) and an upper bound (between the passing
samples around it), which stays `null` when the run is open at either end.

The analyser infers no pass or failure between samples, applies no timing
budget and decides nothing: a check that recovered is reported, not passed.
It reads one regular file of up to 64 MiB, never a link, a pipe or a URL,
and writes only standard output. It cannot tell when the cut and heal
happened beyond the times it is given, and it covers one guest's probe:
compare guests by analysing each probe file against its own boot clock.

## Safety

The guest script refuses before reading anything else unless it runs as
root in a Linux ARM64 VM with the root-owned 0600 `/etc/canaveral-lab-guest`
marker and the `lima-GUEST` hostname. It identifies the client only as a
running task in `NAMESPACE` on the private Canaveral containerd, and
refuses a task whose network namespace is the init process's, the shell's,
a named namespace or one of a `canaverald` or `containerd` process's. The
namespace must hold exactly one link besides `lo`, no WireGuard link, one
global IPv4 address and no default route. The client must be on a routed
slice. Its only route via a gateway must cover the project's /20, with
that gateway as its resolver. Both replica addresses must be in the same
project prefix. The script rechecks the task start time before entering
its namespace.

The client parses every argument first as UID 65534 outside any workload
namespace. It then runs in the task's network namespace only, through
`nsenter --net` and `setpriv`, as `--uid` with no capabilities, no
supplementary groups and `no_new_privs`. Before sampling it checks that its
own network namespace is the task's and that it is not root. It opens only
UDP to the resolver on port 53 and TCP to the two replica addresses on port
8080. Every name it asks is in `cvl` or `cnv`, which the resolver never
forwards upstream, and both addresses must be private. It never prints a
reply body, a header or a name the network sent.

Neither part writes a file, changes a unit, address, route, rule, sysctl or
process, or signals anything; all of their standard input is `/dev/null`.
A run ends after the planned slots, one timeout, or a hard stop 30 seconds
later.

## Limits

- It does not set up the service, the client, the cut or the heal. The
  operator records those, and their times, beside the probe output.
- Boot time has 10 ms steps. Each record's `monotonic_ns` orders samples
  more finely within one run.
- If the task disappears, the probe stays in its original network
  namespace. It marks the client check failed and records UDP connection
  and send errors. Later samples cannot establish what a replacement sees.
- Exactly two replicas, one local. More replicas or a client on a third host
  need another plan.
- A hard stop or a lost `lab run` connection can end the run without its
  summary; the sample lines written before it remain.
- [`service-probe.test.mjs`](service-probe.test.mjs) loads the embedded
  client into the test process and drives it with a virtual clock and fake
  transports. It checks the guest script's guards and read-only rules by
  reading its text. It proves the parsing, the expectations, the records and
  the summary, not a guest, containerd, the resolver, the mesh or `setpriv`.
- [`service-probe-analyze.test.mjs`](service-probe-analyze.test.mjs) runs
  that same client on a virtual clock to write the evidence it analyses. It
  proves the analysis, not a real cut, heal or recorded outage time.
