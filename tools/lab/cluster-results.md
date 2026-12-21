# Cluster and Apple VM rehearsal results

Each section names the revision under test. See the [cluster recipe](cluster.md)
and [Apple VM instructions](../../docs/lab.md#rehearsal-map) for scope.
Repeating an assessment on a saved receipt does not exercise a new build.

## Result at 021928ad (single-machine rehearsal)

These results come from three guests on one Mac. They are not
separate-machine acceptance.

- The three members were active, the gates were open and nginx was
  Ready on c2. HTTP from the task namespace returned 200 with 896 bytes.
- The project DNS probe answered A 10.81.0.194 (TTL 0) for 2 of 8 queries
  over 30 seconds. Every other query returned `SERVFAIL`. Queries returned
  `NXDOMAIN` while the service was `not_ready`. Readiness flapped: the
  observed sequence went from 2 to 10 in 12 minutes.
- Observations committed about every 6.2 seconds. Probe acknowledgements
  advanced about every 12 seconds. Control sets an endpoint's
  `valid_until` to `min(observed_at + 25, probe_at + 28)`. The supervisor
  publishes only while `valid_until − clock` exceeds its 19-second margin.
  That left about two seconds of answers in each 12-second cycle.
- The BusyBox client queried A and AAAA, received `NXDOMAIN` for both and
  exited 1. It opened no TCP connection. Control logged
  `execution_start_indeterminate`. The supervisor logged
  `host_executor_renewal_refused` (`WrongExecution`) and then
  `host_executor_lease_expired`. The same command in a `diag` namespace
  printed `wget: bad address` eight times out of eight.
- The daemon restart kept the task and HTTP 200. The supervisor restart
  replaced the replica, which became Ready 75 seconds later.
- The client deletion stayed `deleting` with `removal_unconfirmed`, a
  known defect at this ref. The server deletion finished in 101 seconds.
  The task, container, netns file and veth were removed. The project bridge
  (down), its two nftables tables and the resolver listener remained.
- The recreated server became Ready in 50 seconds and served HTTP 200.
  Its DNS answered 0 of 10 queries.

## Result at e9c6a447 (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. The store from 021928ad opened unchanged.

- After the upgrade, the client deletion stuck at 021928ad completed.
  nginx was Ready again 34 seconds after the supervisor restarted.
- Project DNS answered 100 of 100 one-second queries with A 10.81.0.194.
  The longest unanswered run was 0 seconds. HTTP returned 200 with 896
  bytes. Readiness did not change in 150 samples over five and a half
  minutes.
- Under capture, the client queried A and AAAA and got A 10.81.0.194. It
  opened TCP from 10.81.0.195 to 10.81.0.194:8080, sent `GET /` and
  received `HTTP/1.1 200 OK`. Control committed `exit_status 0` from the
  host receipt. The replica ended `stopped` with `absence_confirmed`,
  one exit and no restarts. Three client runs each committed exit 0. One
  logged `host_executor_execution_held`
  (`host_executor_engine_unavailable`) and still completed.
- Each client deletion finished within 7 seconds.
- The daemon restart reopened the gate with both direct paths verified
  in 5 seconds. The task stayed Ready, DNS answered 20 of 20 and HTTP
  returned 200. The supervisor restart stopped the replica with
  `absence_confirmed`. Its replacement was Ready 33 seconds later and
  passed the same probe.
- The server deletion finished in 101 seconds. Lease renewal was refused
  with `NotAdmitted`. The task stopped only after
  `host_executor_lease_expired`, 88 seconds after the delete. The task,
  container, netns file, veth and queue files were removed. The project
  bridge (down), its two nftables tables and the resolver listener
  remained; they belong to the project network.
- The recreated server was Ready in 29 seconds. DNS answered 30 of 30
  and HTTP returned 200.
- Queried every 250 ms for five minutes, DNS answered 1200 of 1200 with
  one server. With a second server from the same spec on c2, parallel
  probes of both names each answered 1200 of 1200. Neither server's
  readiness changed. Deleting the second server took 97 seconds, again
  through lease expiry.

## Result at f66dacc4 (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. The new binary replaced the e9c6a447 one on
all three guests and opened the existing store. All three members
stayed active and both member gates reopened with two verified paths.

- The supervisor restart during the upgrade replaced nginx, and the new
  replica was Ready about 50 seconds later.
- Queried every 250 ms for five minutes, project DNS answered 1200 of
  1200 with one server. With a second server from the same spec on c2,
  parallel probes of both names each answered 1200 of 1200. No query
  went unanswered, and neither server's readiness changed.
- Deleting the running second server took 8 seconds. Control fenced its
  execution (`host_executor_assignment_fenced`) instead of waiting for
  lease expiry.
- Under capture, the client queried A and AAAA and got A 10.81.0.194. It
  connected from 10.81.0.195 to 10.81.0.194:8080, sent `GET /` and
  received `HTTP/1.1 200 OK`. Control committed `exit_status 0`. Its
  deletion took 4 seconds.
- Deleting the running nginx took 10 seconds. The task, container,
  netns file, veth and queue files were removed; the project bridge
  (down), its nftables tables and the resolver listener remained. The
  recreated server was Ready in 33 seconds and its DNS answered at once.
- The daemon restart reopened the gate in 6 seconds and kept the same
  task. DNS answered 40 of 40 and HTTP returned 200.
- The executor logged no `host_executor_thread_panicked`,
  `host_executor_endpoint_reads_stopped`,
  `host_executor_dns_thread_restarted`, `host_executor_dns_unavailable`
  or `host_executor_dns_poll_gap` condition. Its only warnings were the
  two fences.

## Result at f38e30e4 (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. The new binary opened the existing store on
all three guests. c3 became a second container host; c1 stayed control
only.

- Overnight, unattended upgrades restarted `systemd-networkd` in every
  guest and removed the mesh peer routes. The gates stayed open, but no
  direct path verified until the routes were re-added; then all six paths
  verified.
- For the single-host checks, c3's permanent budget was set to zero so
  every service landed on c2. Project DNS answered 1200 of 1200 queries
  at 250 ms with one server and 1200 of 1200 for each of two parallel
  servers, with no readiness change. While both ran, c2 logged
  `lease renewal contact failed` with `RateLimited` seven times; no lease
  was lost.
- Deleting the running second server took 8 seconds. Under capture, the
  client resolved A 10.81.0.194, fetched `HTTP/1.1 200 OK`, and control
  committed `exit_status 0`. Deleting the running nginx took 9 seconds;
  the recreated server was Ready in 36 seconds. The daemon restart reopened
  the gate in 7 seconds and kept the same task.
- With c3's budget restored, a two-replica service placed one replica on
  each host. Three replicas placed one on c2 and two on c3. Scaling 3, 2,
  1, 2 kept the c2 replica and placed the new one on c3, the host left
  without one. Deleting the service took 9 seconds.
- Each host resolved the service name only to its own replicas: c2 to its
  one address and c3 to one or both of its own. Every address answered
  HTTP 200 from a task on the same host. Cross-host resolution isn't
  built.

## Result at 1b42a89b (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. The same binary was installed on all three
guests, and the existing store opened without changes. The mesh routes were
intact before the swap. Both gates reopened with two verified paths.
The supervisor restart that installed the binary replaced the running nginx
replica with a new permit. That permit was Ready 35 seconds after the restart,
with no conditions.

- Two `executor-native` runs, the containerd/runc fixture and the network
  packet and coverage fixtures passed in c1. The client watcher answered
  187 of 187 queries in each run, 30 ms at most. No thread panicked,
  stopped or restarted, and the logs show no DNS polling gap.
- With c3's budget set to zero, project DNS answered 480 of 480 queries at
  250 ms over two minutes, with no readiness change. Under capture, the
  client fetched `HTTP/1.1 200 OK` and control committed `exit_status 0`.
  Deleting the running nginx took 8 seconds, and the recreated server was
  Ready in 32 seconds.
- With c3's budget restored, the spread check repeated the f38e30e4
  placement exactly: 1+1, then 1+2, then 1+1, then c2 only, then the new
  replica on c3. Deleting the service took 9 seconds. Each host still
  resolved only its own replicas.
- `replicaSteps` named the right host for every placed replica, matching
  the host that ran and later fenced each permit.
- A 2000-millicore service showed `blocked` with `placement_blocked` /
  `insufficient_budget`. After an edit to 100 millicores, it was Ready on
  c3 in 32 seconds with no conditions.
- The client showed `blocked` with `images_unresolved` for about two
  seconds while its image was resolved, then `placed`.
- Restarting c3's supervisor while a two-replica service ran stopped the
  c3 replica. A new permit was Ready on c3 31 seconds later. Control
  committed no exit for the old permit. `observed` showed `exits: 0` for
  both replicas, and c3's containerd held only the new task.
- After the swap, the only warnings were one `assignment_fenced` per
  deleted or scaled-down permit and one `execution_held`
  (`host_executor_engine_unavailable`) on c3, 88 ms after a fence during
  the scale from 3 to 2. The shim exited 242 ms later and the scale-down
  settled normally.

## Result at e48b202e (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. c1, the first control voter, became a third
container host by the first-node steps; c2 and c3 were unchanged.

- Overnight the daily `systemd-networkd` restart removed the mesh peer
  routes again. nginx's replica was lost; the guest journals had rotated,
  so when is unknown. After the routes were re-added, all six paths
  verified, and control placed nginx again, Ready 45 seconds later.
- One `executor-native` run, the containerd/runc fixture, the network
  packet and coverage fixtures and the Linux mesh wire fixture passed in
  c1. The client watcher's first five queries (2.3 seconds) went
  unanswered before it answered; at 1b42a89b the first query answered.
- The same binary was installed on all three guests. c2 and c3 reopened
  their gates with both paths verified.
- On c1, `node-enrolment.json` appeared one second after `serve` started
  with `--control true --host true`, and the gate was open with both paths
  five seconds later. c1 reported its own mesh read-back as node and
  incarnation 1.
- Over 180 seconds, c1's kernel gate deadline was bound to the current
  boot and refreshed every 5.0 seconds, with 14.96 to 19.95 seconds
  remaining. It never left the 10–20 second self-admission window; c2
  matched.
- A three-replica service put one replica on each host in 33 seconds.
  `replicaSteps` named c1, c2 and c3, and each host's task resolved its
  own replica and answered HTTP 200.
- Restarting c1's control unit reopened the gate in 7 seconds. The c1
  task kept its PID and permit and stayed Ready.
- Restarting c1's supervisor froze and emptied the old cgroup at once.
  The new permit was Ready 34 seconds later, with no committed exit.
- With control stopped, every container ran until its last armed
  deadline. The first 250 ms sample after the deadline found its cgroup
  frozen and empty: c3 by 128 ms, c2 by 34 and 167 ms, c1 by 41 ms. All
  ended `host_executor_lease_expired`, about 88 seconds after the last
  renewal. After the control unit started again, the API answered in
  12 seconds, and all four replicas were Ready 40 seconds after the start.
- With c1 and c3 budgets at zero, two servers on c2 answered 1200 and
  1199 of 1200 DNS queries at 250 ms. The only miss was the second
  server's first query, a SERVFAIL as it turned Ready. Readiness didn't
  change, and c2 logged no `RateLimited` renewal failure.
- Under capture, the client resolved A 10.81.0.195, fetched
  `HTTP/1.1 200 OK`, and control committed `exit_status 0`. Deleting the
  running second server took 9 seconds.
- New services showed `pending`, then `placed`, with no `blocked` or
  `images_unresolved`, polled every 0.3 seconds.
- Scaling a six-replica service (2+2+2) to three fenced one replica per
  host. No `host_executor_engine_unavailable` appeared on any host.
- From a tenant task on c1 or c2, only UDP 53 on the bridge gateway
  answered. c1's control ports 18080, 18443 and 18444 timed out on the
  gateway, because the project input guard drops all other bridge input.
  The primary, mesh endpoint and overlay addresses were unreachable: the
  task network has only its on-link /28 and no default route. This was a
  hand-made probe from the task's network namespace.
- While control was down, c2 and c3 logged the mesh plan fetch and
  inventory contact failures as `could not authenticate a control node
  with the configured trust bundle`, although nothing was listening.

## Result at 8d4053b0 (single-machine rehearsal)

The same three guests on one Mac ran this result too. It is not
separate-machine acceptance. A new installation was formed: c1 runs
control, and c2 and c3 left and joined again from a clean state with the
8d4053b0 binary. Both hosts run routed project networks behind the mesh
namespace, with a /26 slice per host in a /20 per project.

- The first placements on the re-joined hosts were refused on both hosts
  as `host_executor_prepare_unconfirmed`. The container journal recorded
  `Refused: Ownership`: the organisation's containerd namespace still
  carried the `canaveral.journal` label of the executor state from before
  the re-join. Neither the executor log nor control named the reason.
  After its images were removed and the namespace was deleted, the next
  placement was Ready. The completed clean-state step is below.
- A host switched from local to routed after its last project was
  deleted placed the same project again, Ready in 31 seconds, with its
  mesh gate open. Project links generated no IPv6 address.
- Single host: nginx Ready in 33 seconds. Queried every 250 ms for two
  minutes, project DNS answered 480 of 480 and HTTP returned 200. A
  busybox client fetched the page and control committed `exit_status 0`.
  Deletes took 6 to 13 seconds.
- Two replicas, one on c2 and one on c3, were Ready in 35 seconds. A
  busybox client on each host resolved both addresses with its own host's
  replica first, and fetched `HTTP/1.1 200 OK` from the other host's
  replica. Captures on both hosts show the flow on `cnvwg0` and the
  WireGuard packets between the two endpoints.
- A second project's client got SERVFAIL for the first project's name and
  `Network unreachable` for its addresses: its task network routes only
  its own project's /20. A capture in the mesh namespace showed no frame
  towards the other project. From a project task, the host and peer
  addresses, mesh endpoints and control ports were unreachable; SYNs to
  the project gateway's TCP 22 and to another host's project resolver got
  no reply. Only port 53 on the task's own gateway answered.
- Scaling from two replicas to one: the other host's client stopped
  receiving the removed replica's address 0.58 seconds after the edit,
  and the removed replica's own host 0.12 seconds after it.
- Stopping c3's supervisor: c2's client stopped receiving c3's address
  5.4 seconds later. c3's own workloads got no DNS answers until the
  supervisor started again, because the supervisor serves the project
  resolver. When it started 90 seconds later, it contained both c3 tasks
  and control placed them again; c3's address returned to c2's answers
  35 seconds after the restart.
- Deleting a project's only workload on a host removed that host's
  slice: its bridge, route, nftables tables and conntrack entries within
  7 seconds, and the peer's route and `AllowedIPs` entry by the time the
  delete finished. Two unreplied UDP entries on the peer expired on their
  normal timeout instead of being flushed.
- Closing a host's gate by deleting one mesh route: the worker logged
  `mesh_enforcement_diverged`, repaired the route and logged
  `mesh_enforcement_repaired`. Remote answers stopped 0.32 seconds after
  the deletion and returned 2.1 seconds after it. Stopping the mesh
  worker with SIGSTOP ended remote answers in 1.8 seconds; 10 seconds
  later the member logged `mesh_unavailable` and the resolver returned
  SERVFAIL for local names too, until the worker continued.
- `systemctl restart systemd-networkd` on c2 removed both peer routes
  with or without the `networkd.conf.d` drop-in from the README. networkd
  drops and re-adds the DHCP address on start, and the kernel deletes
  every route through that subnet. No condition was logged, the gate
  stayed open with unverified paths, and cross-host traffic stayed down
  until the routes were added by hand. `provision_mesh_linux.sh prepare`
  refused to check the topology (`namespace contains an unowned
  interface`) because the routed project bridges live in the mesh
  namespace. With `KeepConfiguration=dhcp` in a drop-in for the uplink's
  `.network` file as well as the README drop-in, the restart interrupted
  nothing; either setting alone did not.
- Confirmation at 55526783: the binary replaced 8d4053b0 on all three
  guests; all gates reopened with both paths and the two replicas were
  Ready 35 seconds after the host restarts. The Linux mesh wire fixture,
  including the repair stages, and the `core/linux-mesh-wire` coverage
  check passed in c1. The networkd restart behaved as at 8d4053b0: with
  the README drop-in only, both peer routes went, no condition was
  logged and traffic stayed down until the routes were added by hand;
  with both drop-ins, nothing was interrupted.

## Historical mesh and container rehearsal at 28c086b9

The same three guests on one Mac ran this result. It is not
separate-machine acceptance. 28c086b9 contains 17e5ebc1, which adds the
underlay route check, and it replaced 55526783 on all three guests in
place. All gates reopened with both paths and the two replicas were
Ready 35 seconds after the host restarts.

| Check | Head | Result |
| --- | --- | --- |
| Routed project networks: a /26 slice per host, no IPv6 on project links | 8d4053b0 | Pass |
| Cross-host names and HTTP between replicas on c2 and c3 over `cnvwg0` | 8d4053b0 | Pass |
| Project isolation: other projects, host, peers, endpoints and control unreachable; only the task's own gateway port 53 answers | 8d4053b0 | Pass |
| Scale-down withdraws the removed replica's name (0.58 s remote, 0.12 s local) | 8d4053b0 | Pass |
| Last workload on a host removes its slice locally and on the peer | 8d4053b0 | Pass |
| Mesh route deleted: diverged, repaired, remote names back in 2.1 s | 8d4053b0 | Pass |
| Linux mesh wire fixture (`test_mesh_linux.sh`) | 28c086b9 | Pass |
| Daemon mesh script, eight asserts including `ACTUAL_DAEMON_MESH_PROVISION_PROJECT_LINKS` and `ACTUAL_DAEMON_MESH_UNDERLAY_ROUTE_RESTORE`; `core/linux-mesh-wire` coverage check | 28c086b9 | Pass |
| networkd restart without drop-ins: `mesh_underlay_route_missing` logged and in status, remote names stop, gate stays open | 28c086b9 | Pass |
| `provision_mesh_linux.sh prepare` restores the routes with project bridges present; `mesh_underlay_route_restored` logged | 28c086b9 | Pass |
| networkd restart with both drop-ins: no interruption, no condition | 28c086b9 | Pass |

- networkd restart on c2 without the drop-ins, run twice. Both peer
  routes went. The member logged `mesh_underlay_route_missing` for both
  endpoints and peers 0.08 and 0.39 seconds after the restart. Local
  status showed `needsOperator: mesh_underlay_route_missing` and both
  peers `underlayRouteMissing` with no verified path by the next poll,
  0.30 and 0.47 seconds after it. c2's client stopped receiving c3's
  replica address 0.30 and 0.50 seconds after the restart. Every gate
  stayed open, and c1 and c3 kept their verified path to each other.
  c1 and c3 marked c2 unverified 16.8 and 18.2 seconds after the
  restart, and c3's client stopped receiving c2's address at 18.3
  seconds.
- Recovery: `prepare` ran 25.2 and 25.5 seconds after the restart and
  exited 0 with the project bridges present. The member logged
  `mesh_underlay_route_restored` 0.36 and 0.39 seconds after `prepare`
  started, and `needsOperator` cleared at the next poll. HTTP from c2's
  client to c3's replica returned 1.8 and 3.2 seconds after `prepare`
  started; both answers were back in every client 3.6 and 5.2 seconds
  after it.
- Observation: during the episode c2's own client also lost the name of
  c2's healthy local replica. It got SERVFAIL from 23.8 and 27.9 seconds
  after the restart (in the second run, 9.7 seconds after c3 marked c2
  unverified) until 2.1 and 3.5 seconds after `prepare` started, and the
  local address came back 1.5 and 1.6 seconds after the remote one. The local
  resolver serves a name only while control's committed endpoint
  evidence is current, and no log line names the lapse.
- With both drop-ins on c2, `systemctl restart systemd-networkd`
  re-acquired the DHCP address and changed nothing: for 75 seconds
  every sample on c1, c2 and c3 showed both answers, HTTP 200, all paths
  verified and no condition, and the three peer routes stayed.
- The mesh wire fixture failed once at 17e5ebc1 in the stage
  "restarted adapter stays closed through apply and path selection": no
  echo reply over the overlay to 10.123.42.2, with no handshake on the
  fixture's peers. It passed at 55526783, 7ab446c2 and 28c086b9, so it
  is recorded as an intermittent failure without a
  cause.

The recipe now lists both drop-ins and the rule for hosts without them; see
[Verify guest and network prerequisites](cluster.md#verify-guest-and-network-prerequisites).

## Historical mesh and executor follow-up

The same three guests on one Mac ran these checks. They are not
separate-machine acceptance. 9e87f027 replaced 28c086b9 on all three
guests in place; the executor restarts replaced every task and the two
replicas were Ready again about 38 seconds after the host restarts.

| Check | Head | Result |
| --- | --- | --- |
| `core/container-native` job: `containerd_native`, including the fresh journal reading a foreign namespace and the operator clear; fixture cleanup; both library tests; coverage check | 4cd7de88 | Pass |
| Host executor fixture | e477a073 | Pass |
| Host executor fixture with the container output case: `exit_status 42` committed, known stderr read | 1ccc93e5 | Pass |
| Mesh worker frozen 20 s on c3: kernel attachment deadline keeps advancing | 28c086b9 | Pass |
| Host executor stopped 120 s on c3: kernel cuts traffic at the attachment deadline, tasks keep running until the executor returns | 9e87f027 | Pass |

### Mesh worker frozen on c3 (28c086b9)

SIGSTOP to `canaveral-lab6-mesh-worker` on c3 for 20.3 seconds. The
executor reaches control over the LAN, not the mesh, and kept doing so.
Both attachments' kernel deadlines were renewed every 2.5 seconds and
stayed 82 to 87 seconds ahead throughout. c2's replica left c3's answers
after 2.2 seconds and status showed `mesh_unavailable` with the gate
closed at 5.6 seconds. c3's own replica name returned SERVFAIL from 12.2
seconds until after SIGCONT, and came back 6.7 seconds after it (16
seconds in an earlier repeat). With the gate closed the host stops
reporting running work to control, and control's endpoint row for the
local replica lapses.

### Host executor stopped on c3 (9e87f027)

`systemctl stop canaveral-lab6-executor` on c3 for 120 seconds; the
member daemon and mesh worker kept running. Seconds from the stop:

| t (s) | c3 tasks | Kernel attachment | Workload traffic | Names |
| --- | --- | --- | --- | --- |
| 0 | Running | Deadlines stop advancing, 82 and 84 s left | Normal | c3 queries refused (ICMP); the resolver runs in the executor |
| 5 | Running | Counting down | Normal | Control shows `execution_supervision_lost`; c2 drops c3's address at 6.5 s |
| 83 to 85 | Running | Set elements expire | Cut: c2 to c3's replica at 83.2 s, c3 to c2's replica at 85.3 s | c3 queries time out |
| 120.1 | Running | None | Cut | Executor started |
| 121.6 | Both stopped by the executor, deleted by 128.6 s | | | |
| 133.4 | | | | Executor logs `host_executor_namespace_removed` with two images |
| 150 to 153 | Replacements running | New attachments | c2 to the new replica: HTTP 200 at 150.7 s | |
| 164.1 | Replacement Ready | | | c3's address back in c2's answers |

- The replacement served 30.6 seconds after the executor returned and
  was Ready after 44 seconds. About 16 seconds of that followed the
  namespace removal, which deleted the two images the replacement then
  needed again.
- From 191.8 to 198.0 seconds c2's answers dropped c3's address once
  more, with one SERVFAIL, and control briefly showed
  `execution_supervision_lost`. No log line names a cause; HTTP stayed
  up.

### Intermittent fixture failures

- Host executor fixture at 887f43ba: the control store failed to reopen
  in the main case's setup (`renewal_tests.rs:213`, `RaftStartup`,
  after openraft logged `to-Raft tx send error`). The same case passed
  at 7ab446c2, e477a073 and 1ccc93e5.
- `test_mesh_linux.sh` at 17e5ebc1: the restarted-adapter stage failed
  once. The cause is a fixture timing race; c9396608 renews the second
  fixture's grant before each reconnect.

## Local names at 7fed6382 (single-machine rehearsal)

The same three guests on one Mac ran these checks. They are not
separate-machine acceptance. 7fed6382 replaced 9e87f027 on all three
guests in place. Each check compares with the earlier measurement above.
Times are seconds from the action.

| Check | Expected | Result |
| --- | --- | --- |
| Mesh worker frozen 20 s on c3 | Local name answers throughout; remote name withdrawn and back; `placement_poll_withheld` once | Pass |
| networkd restart on c2 without the drop-ins | Local name answers throughout; rest as before | Pass |
| c3 cut off from control for 40 s | Local name answers; no `host_executor_local_name_withdrawn` | Fail: withdrawn at 2.6 s |
| c3 cut off from control for 100 s | Local name ends no later than the attachment deadline, withdrawal logged with a cause | Ended at 3.3 s with cause `read_failed`; tasks stopped at the lease expiry |
| Executor stopped 30 s on c3 | Images kept, replacement much sooner than 30.6 s | Images kept; replacement served after 26.6 s |

- Mesh worker freeze: c3's client got c3's own replica address in every
  answer. c2's replica left the answers at 2.2 seconds and returned at
  20.8 seconds, 0.35 seconds after SIGCONT. The gate was closed from
  5.3 to 20.3 seconds. The member logged `placement_poll_withheld`
  (`executing: 2`) once, at 2.7 seconds, and `mesh_unavailable` at
  10.2 seconds. No local-name withdrawal or restore was logged.
- networkd restart: c2's client got c2's own replica address throughout.
  `mesh_underlay_route_missing` was logged at 0.5 seconds; c3's address
  left c2's answers at 0.7 seconds. c2 logged `placement_poll_withheld`
  at 13.9 seconds. `prepare` ran at 25.5 seconds and
  `mesh_underlay_route_restored` followed 0.05 seconds later; HTTP to
  c3's replica returned 2.1 seconds and both answers 2.8 seconds after
  `prepare` started.
- Control cut: an `inet` table in c3's host namespace dropped output to
  and input from control's LAN address, 192.168.104.1, and was deleted
  afterwards. Mesh traffic to c1's endpoint was not affected and both
  peers stayed verified. With 40 seconds the executor logged
  `host_executor_local_name_withdrawn` with cause `read_failed` for both
  of c3's permits at 2.6 and 2.7 seconds, and c3's client got SERVFAIL
  from 3.3 seconds. The member logged `lease renewal contact failed`
  (`Tls`), the mesh worker `mesh plan fetch failed` (`could not
  authenticate a control node with the configured trust bundle`), and
  the gate went `expired` at 18.5 seconds, which cut HTTP to c2's
  replica at 20.2 seconds. After the rules were removed at 40.2 seconds
  the gate reopened at 40.8 seconds, the withdrawals were logged again
  with cause `row_absent`, `placement_poll_withheld` was logged at 42.3
  seconds, and `host_executor_local_name_restored` followed at 43.9
  seconds for the client and 55.9 seconds for the replica; the replica's
  address returned to the answers at 56.0 seconds.
- With 100 seconds the local name ended at 3.3 seconds as before, the
  gate expired at 15.5 seconds and queries timed out at 85.7 seconds when
  the kernel attachment expired. The executor logged
  `host_executor_lease_expired` for both permits at 86.6 and 87.6
  seconds and the tasks were gone by 88.5 seconds. After the rules were
  removed at 100.2 seconds, replacement tasks ran at 115.7 and 127.8
  seconds.
- Executor stopped 30 seconds: the restarted executor stopped both tasks
  within 0.4 seconds and logged no `host_executor_namespace_removed`.
  The replacements ran 18.6 and 26.7 seconds after the restart, HTTP
  from c2 to the new replica returned at 26.6 seconds and the replica
  was Ready at 41.7 seconds. Control dispatched the replacement after it
  had observed the old task stopped. In the 155 seconds after the
  restart, names stayed stable and no `placement_poll_withheld` was
  logged on c3.
- Control on c1 logged `mesh plan fetch failed` with `Store unavailable
  (unavailable)` at 20:56:57, 20:58:12, 21:00:32, 21:01:02, 21:01:17 and
  21:02:17 UTC, none during the executor stop.

## Ingress native fixture at e646bcf2 (single-machine rehearsal)

The host executor fixture ran in c1 with the ingress case
`routed_ingress_admits_exact_ports_and_withdraws_before_address_reuse`.
It is ingress's first native run to reach the traffic checks. The main
host executor case passed.

| Section | Result |
| --- | --- |
| Production preparation, one ingress link, no IPv6 address or route on either side | Pass |
| Forwarding to a local backend and to a remote backend over the synthetic mesh link | Pass |
| Exact-port isolation: denied destinations refused | Pass |
| Cutoffs: new connections refused after the admission cutoff, no payload forwarded after the flow cutoff | Pass |
| Withdrawal: ports and gates removed, exact port refused, a live stream closed | Pass |
| Journal recovery: a restarted worker clears the previous worker's row and links | Pass |
| Fence cleanup | Fail |

The fence cleanup fails at `native.rs:677`: the restarted worker's
`prepare` for the second, fenced publication returned no ports where one
was expected. Earlier heads failed sooner: 3558259d at the IPv6 check,
which expected one `ip -j -6 addr` entry with empty `addr_info` where
iproute2 6.1 prints `[]` for a link without IPv6, and 7ab446c2 because
the fixture's journal roots were not private.

## Ingress native fixture at 4d90c57c (single-machine rehearsal)

The host executor fixture ran once in c1 with the ingress case, and the
ingress case ran twice more from the same test binary.

| Run | Result |
| --- | --- |
| Fixture: main case, ingress case (23.2 s), both ingress unit tests | Pass, all seven sections |
| Ingress case, repeat 2 | Fail in the withdrawal section |
| Ingress case, repeat 3 (24.1 s) | Pass, all seven sections |

Repeat 2 failed at `native.rs:622` with `Elapsed`: after the cutoffs the
platform prepared again, and a direct probe to the exact local backend
was not accepted within the wait. The only worker diagnostic in that run
was `ingress packet gate update deferred kind=NotConnected`. The fence
cleanup section, which failed at e646bcf2, passed in both other runs.

Linking the fixture's test binary needs about 2.5 GB of memory. With
six build jobs on a 2-CPU, 4 GB guest without swap the kernel killed
`ld`; two jobs linked it.

## Ingress native case at f4c48ed0 (single-machine rehearsal)

The ingress case ran three times in a row in c1 from one test binary,
built with two jobs.

| Run | Result |
| --- | --- |
| 1 (26.9 s) | Pass |
| 2 | Fail at `native.rs:656`, `Elapsed` |
| 3 (28.6 s) | Pass |

The worker's timings were the same in all three runs: attachment
preparation 729 to 1485 ms when cold and 141 to 224 ms afterwards, gate
installation 110 to 121 ms with `installed=true` every time. Run 2
failed at the same step as the earlier 4d90c57c failure: after the flow
cutoff the fixture waited for the listener and its gate, the gate was
installed in 118 ms, and the direct probe to the exact local backend was
still not accepted within the wait. Three passes in a row were not
reached.

## Ingress native case at 993d5a48 (single-machine rehearsal)

This commit rounds the combined gate deadline once and admits against the
kernel's effective cutoffs. The ingress case ran five times in a row in
c1 from one test binary, built with two jobs. The plan was three runs,
then two more if all three passed, because the earlier failure rate was
one in three.

| Run | Result |
| --- | --- |
| 1 (27.4 s) | Pass |
| 2 (25.3 s) | Pass |
| 3 (25.8 s) | Pass |
| 4 (26.4 s) | Pass |
| 5 (27.1 s) | Pass |

No probe timed out, so the fixture's network dump never ran. The
worker's timings matched the earlier runs. Attachment preparation took
197 to 1884 ms, plus one 0 ms re-preparation in each run. Gate
installation took 104 to 124 ms, with `installed=true` every time. The
`native.rs` step that failed at 4d90c57c (line 622) and at f4c48ed0
(line 656) passed all five times. Five passes in a row is evidence
against the earlier one-in-three rate. It does not prove the race is
gone, and it covers only this guest on one machine.

## Guest journal size

Control logs every Raft heartbeat at INFO, about ten lines a second, for
example:

```json
{"level":"INFO","fields":{"message":"openraft::core::raft_core::RaftCore<_, _, _, _>::handle_api_msg: received RaftMsg::ExternalCommand, cmd: Heartbeat"},"target":"openraft::core::raft_core"}
```

The target is the `openraft::core::raft_core` module. Within one session
this filled c1's journal to 1 GB and, with the build output, left too
little space to link the fixtures. The recipe now vacuums the journal on
the control guest before a build; see [Provision and build](cluster.md#provision-and-build).

## Control cut and journal volume at ce1c50a2 (single-machine rehearsal)

The same three guests on one Mac ran these checks. They are not
separate-machine acceptance. ce1c50a2 replaced 7fed6382 on all three
guests in place; 7fed6382 stays the rollback. The control path was cut
on c3 as before, with an `inet` table dropping host-namespace packets to
and from control's LAN address. Permit 82 is c3's nginx replica and
permit 83 c3's busybox client. Times are seconds from the cut.

| Check | Result |
| --- | --- |
| 40 s cut: c3's own names during the cut | Held throughout; no withdrawal |
| 40 s cut: after the path returns | Both withdrawn with `row_absent` at 41.4 s; client restored 3.3 s after the path returned, nginx 18.7 s after, following `permanent_report_stale` for its report |
| 100 s cut: c3's own names | Held until the kernel attachment deadline: queries timed out at 87.7 s; `host_executor_lease_expired` at 88.3 and 89.7 s stopped both tasks |
| Control journal | About 580 lines a minute before, none in five minutes after |
| `control_store_unavailable` | None on any guest after the deploy |
| Mesh worker freeze and networkd restart | Local names held, as at 7fed6382 |

- 40 s cut: c2's replica left c3's answers at 3.0 seconds and c3's left
  c2's answers at 13.5 seconds. The gate expired at 19.1 seconds and cut
  HTTP to c2's replica at 21.0 seconds. The path returned at 40.2
  seconds; the gate reopened at 41.6 seconds. Both of c3's names were
  then withdrawn with cause `row_absent`, and c3's client got SERVFAIL
  until 49.5 seconds for the remote name and 58.7 seconds for its own
  replica. The client's name was restored at 43.6 seconds. The nginx
  report was refused with `permanent_report_stale` at 42.0 seconds and
  its name was restored at 58.9 seconds.
- 100 s cut: both names were withdrawn with cause `read_failed` at 2.0
  and 2.1 seconds and restored 0.4 seconds later; c3's client saw one
  SERVFAIL. c3's own replica then answered until 87.7 seconds, when the
  kernel attachment expired. No local-name withdrawal was logged at the
  deadline; the lease expiry stopped the tasks instead. After the path
  returned at 100.2 seconds, replacements ran at 117.6 and 129.7 seconds
  and c3's address returned to c2's answers at 142.5 seconds.
- Mesh worker freeze: c3's own replica answered every second; the remote
  name left at 1.2 seconds and returned at 20.8 seconds;
  `placement_poll_withheld` was logged once.
- networkd restart on c2 without the drop-ins: c2's own replica answered
  throughout; `prepare` restored the routes and both names returned 1.1
  seconds after it started.
- Control logged 2897 lines in five minutes before the deploy, all but
  one from `openraft`, and none in five minutes after it.
- Afterwards nginx had two Ready replicas and both clients were Ready.

## Control cut, executor stop and a crash at 5cef7ae0 (single-machine rehearsal)

The same three guests on one Mac ran these checks. They are not
separate-machine acceptance. 5cef7ae0 replaced ce1c50a2 on all three
guests in place, and ce1c50a2 stays the rollback. It adds two things:
9b0b42ab resynchronises a report that control refuses as out of
sequence, and 5cef7ae0 adds the replacement milestone lines. Times
below come from journal timestamps.

| Check | Result |
| --- | --- |
| 40 s cut: c3's names after the path returns | Both withdrawn with `row_absent` 0.4 and 0.5 s after the path returned. Client (permit 88) restored after 3.2 s, nginx (permit 89) after 10.3 s. No `permanent_report_stale` and no `placement_report_resync`, so the resync path did not run |
| Executor stop for 30 s on c3 | Both old permits were classified `absent` with `reported_as_exit=false`, and no back-off was held. Offer to task start took 7.3 s for the client and 15.1 s for nginx |
| SIGKILL of c3's nginx main process | Classified `exited` (137, `reported_as_exit=true`) after 0.6 s. Control logged `control_restart_backoff_held` 3.6 s after the kill and never released it. The replica stayed stopped for more than 150 s because the spec says `restartPolicy: never` |
| Final state | nginx 2/2 Ready after two spec edits (see below), both clients Ready |
| Store unavailability since the deploy | Five lines on c1 and one on c2, against none after the ce1c50a2 deploy (see below) |

40 s cut. Times are seconds from the cut.

- The gate expired at 17.4 s and HTTP to c2's replica stopped at 19.0 s.
- The path returned at 40.1 s. The gate reopened at 40.8 s and HTTP
  returned at 42.1 s.
- c3's names were withdrawn at 40.5 s (client) and 40.6 s (nginx), both
  with cause `row_absent`. c3's client got SERVFAIL from 41.3 to 48.5 s.
- The client's name was restored at 43.3 s and nginx's at 50.4 s. c2's
  client saw c3's address again at 49.7 s.
- The member logged `placement_poll_withheld` once. No report was refused,
  so the 9b0b42ab change was not exercised. The nginx delay matches its
  readiness being re-established after the lapse: two health-check
  successes at a 5 s interval. That explanation is an inference; no log
  line records it.

Executor stop for 30 s on c3: the stop was at 22:23:49.5 and the restart
at 22:24:19.7. Permit 92 is the client's replacement and permit 93 is
nginx's.

| Milestone | Client (92) | nginx (93) |
| --- | --- | --- |
| Old permit classified `absent` | 22:24:24.0 (permit 88) | 22:24:25.4 (permit 89) |
| `control_replacement_offered` for cleanup | 26.9 | 28.9 |
| `control_replacement_offered` for the new permit | 28.9 | 30.9 |
| `placement_dispatch_received` | 30.08 | 30.93 |
| `placement_start_handed_off` | 30.18 | 31.03 |
| `taken` (queued ms) | 30.27 (93) | 31.36 (349) |
| `authorized` | 30.56 | 31.65 |
| `images_pulled` | 32.61 | 42.48 |
| `images_ready` | 33.45 | 43.32 |
| `created` | 34.41 | 44.25 |
| `network_attached` | 35.03 | 44.89 |
| `task_started` | 36.21 | 46.02 |
| `placement_start_confirmed` | 37.21 | 47.86 |
| Ready in the service view | Not polled; the client has no health check | Between 57 and 61 (polled every 4 s) |

- Control logs `control_replacement_offered` both when it offers the old
  permit for cleanup and when it offers the new one
  (`remote_placement.rs`, the `ready_to_clean` branch). The first line
  for each service was the cleanup offer. No
  `control_replacement_reserved` line appeared, because the replacement
  reused the existing reservation on c3.
- From the new-permit offer to task start took 7.3 s for the client and
  15.1 s for nginx. Image work dominates: the `authorized` to
  `images_pulled` step took 2.0 s for busybox and 10.8 s for nginx.
  Unpacking took 0.8 s, create about 1 s, network attach 0.6 s and task
  start 1.1 to 1.2 s.
- The two tasks started 9.8 s apart, and 8.8 s of that is the nginx pull.
  Before the pulls, the offers were 2.0 s apart and the dispatches 0.85 s
  apart. During the restore rollouts below, nginx's pull also took 9.1
  to 10.8 s alone, on both c2 and c3. So its length comes from the image
  itself, not from contention.
- The executor took 4.4 and 5.7 s after its restart to classify the two
  old permits. Control offered the new permits 4.9 and 5.5 s after that.

SIGKILL of nginx on c3. The kill was at 22:27:19.30, against the nginx
master process of permit 93.

| Time | Line |
| --- | --- |
| +0.59 s | c3: `host_executor_exit_classified`, `result=exited`, `natural_exit=(0, 137)`, `reported_as_exit=true` |
| +1.21 s | control: committed remote container exit, status 137 |
| +1.65 s | control: `control_replacement_offered` (cleanup of permit 93) |
| +3.64 s | control: `control_restart_backoff_held` |
| +3.65 s | control: `control_replacement_offered` (cleanup again) |
| Then nothing for 150 s | No release, no dispatch. The service shows `93:stopped:x1`, `r0:placed@c3` and `replica_unready` |

- The hold never ended because the spec says `restartPolicy: never`. For
  a single-container service, control's `PermanentRestart` record then
  has no retry time, so `restart_blocked` stays true. That is the
  specified behaviour, but the log line names it as a restart back-off.
  `containers.md` defines that line as waiting out 2^exits s plus the
  10 s margin. A crash test with a timed back-off needs a service with
  `onFailure` or `always`.
- `containers.md` says a slot whose restart policy suppressed a
  replacement reads `pending`. Here the step stayed `placed@c3`.
- Restoring nginx: resubmitting the same spec only raised the record
  version (163 to 164) and kept generation 1, so nothing was replaced.
  Editing the health-check timeout from 3 s to 2 s opened generation 2,
  and editing it back opened generation 3. Each rollout reached 2/2 Ready
  in 46 s. The spec is unchanged from before the test.

Store unavailability: since the deploy, control logged
`control_store_unavailable` once, for a `mesh_plan` request at 22:21:46.4
with cause `unclassified`. That was 50 s after the cut's path returned.
c2's mesh worker logged the matching fetch failure. c1's own mesh worker
logged `mesh plan fetch failed: Store unavailable` at 22:23:50.9,
22:25:25.8, 22:28:55.8 and 22:29:50.8. The ce1c50a2 sweep found none. No
effect on serving was visible.

## Control cuts at 27215d3d and regressions at 2a53105c and 6f726bf9 (single-machine rehearsal)

The same three guests on one Mac ran these checks. They are not
separate-machine acceptance. 27215d3d replaced 5cef7ae0 on all three
guests in place, and 5cef7ae0 stays the rollback. It adds three changes:

- ad2f7367 holds the own name until the first blackholed read is
  recorded.
- d1d1af1a names the attachment deadline when the own name's hold ends.
- 27215d3d retries an unreached placement report at the next 250 ms
  step.

Each cut dropped c3's host-namespace packets to and from control, as
before. Permits 98 and 102 are c3's busybox client and permits 99 and
103 its nginx replica. A poller on c1 read both services every 0.25 s.

| Check | Result |
| --- | --- |
| Own names during a cut (eleven cuts) | No `read_failed` withdrawal and no SERVFAIL or missing own address on c3 while any cut was in place |
| 10 s cuts (five) | No withdrawal during the cut. After the path returned, cuts 1 to 3 withdrew both names with `row_absent` for 1.1 to 3.4 s; cuts 4 and 5 withdrew nothing |
| 100 s cut | Own names answered until the kernel deadline. `host_executor_local_name_withdrawn` with cause `attachment_deadline` at +86.58 s (client) and +88.48 s (nginx), each 0.05 s before `host_executor_lease_expired` |
| 40 s cuts (five, start offsets 0 to 2.4 s across a 3 s period) | Both names withdrawn with `row_absent` on recovery every time. nginx was refused with `permanent_report_stale` followed by `placement_report_resync` in all five cuts |
| Store unavailability | Twelve `mesh plan fetch failed: Store unavailable` lines from c1's own mesh worker on a 15 s grid, not tied to the cuts; no `control_store_unavailable` |
| Ingress case at 2a53105c, three runs | Pass, Pass, Pass (23.2, 26.4 and 24.2 s) |
| Host executor fixture with container output at 6f726bf9, one run | Fail: panic at `host_executor_native.rs:1075` (see below) |
| Final state | nginx 2/2 Ready, both clients Ready |

40 s cuts. Times are seconds after the path returned. "Resync" is the
`permanent_report_stale` refusal and the `placement_report_resync` line,
logged together. "First nginx report" is when the poller saw the replica
`not_ready`, which is the first report control accepted after the
resync.

| Cut (offset) | Names withdrawn | Client name back | Resync | First nginx report | nginx name back |
| --- | --- | --- | --- | --- | --- |
| 1 (0.0 s) | 1.12, 1.19 | 3.80 | 3.58 | 4.26 | 10.88 |
| 2 (0.6 s) | 0.24, 0.32 | 3.88 | 3.89 | 4.66 | 11.54 |
| 3 (1.2 s) | 0.20, 0.30 | 3.09 | 3.07 | 3.82 | 13.76 |
| 4 (1.8 s) | 0.42, 0.55 | 4.09 | 3.81 | 4.49 | 14.60 |
| 5 (2.4 s) | 0.30, 0.39 | 1.05 | 1.56 | 2.29 | 12.41 |

- At 5cef7ae0 the client's name came back after 3.2 s and nginx's after
  10.3 s, without a refusal. Here the client took 1.05 to 4.09 s and
  nginx 10.9 to 14.6 s, so recovery is no faster.
- The first report accepted after the path returned came 1.6 to 3.9 s
  later. That is not the single 250 ms step that 27215d3d describes.
  Debug logs on `canaverald::node_enrolment::placement` would show the
  held report, but the daemon's log filter is fixed at INFO with no
  environment override (`main.rs`), so the deployed binary cannot emit
  them without a code change. Socket counts sampled every 0.25 s did not
  settle the question.
- After the resync, nginx's name returned 7.3 to 10.9 s later. That
  matches the documented open question: after the lapse, control needs
  one running report and then two passing probe reports at a 5 s
  interval.
- Every cut hit the refused-report path, so the author's 1 s
  health-check recipe was not needed.
- Gate timeline in each 40 s cut: the gate expired 15.5 to 17.8 s into
  the cut and reopened 0.5 to 1.7 s after the path returned.

10 s cuts. Times are seconds after the path returned. A dash means
nothing was withdrawn.

| Cut | Client withdrawn / back | nginx withdrawn / back |
| --- | --- | --- |
| 1 | 1.40 / 3.77 | 2.67 / 5.16 |
| 2 | 2.01 / 3.26 | 2.01 / 5.85 |
| 3 | 3.51 / 6.17 | 0.39 / 2.58 |
| 4 | - | - |
| 5 | - | - |

The service view stayed Ready, with no conditions, throughout all five
10 s cuts. c2's client also lost c3's nginx address for about 3 s in
cuts 1 to 3, so control's endpoint page dropped the rows. A likely
mechanism, inferred and not logged: a row's validity runs from its last
committed report, the running grant of 25 s less the consumer's 11 s
margin. A 10 s cut plus up to 3 s of report cadence can therefore reach
the edge before the first report after the path returns lands. A 10 s
cut therefore does not always keep the names published.

Follow-up, from a local model and not rehearsed on the guests: the
member loop reproduces the gaps. Requests during the cut hang at the 4 s
connect bound. A failed poll then waited the full 2 s pause, and the scan
resumed where it had stopped, so work before that point waited a further
pause. The model's replicas went up to 14.75 s without an accepted report.
The loop now catches up at the 250 ms step, for up to 56 lost requests
before it returns to the 2 s pause (see [the container
guide](../../src/core/compute/backends/container/guide.md#service-readiness-timing)).
A 10 s cut stays within that bound.
In the model the worst gap fell to 14.25 s. The remainder is the wait for
the next SYN retransmission, so a 10 s cut can still withdraw a name
briefly.

100 s cut. The kernel's live set elements expired at +84.18 and +86.18
s. The `meta time` cutoffs were +86.0 and +88.0 s, 1.8 s later. c3's
client query timed out at +84.56 s. The two `attachment_deadline` lines
came 0.58 and 0.48 s after their `meta time` cutoffs. After the path
returned at +100.1 s, replacements started at +116 and +127 s, and
nginx was 2/2 Ready at +137.7 s.

Container output fixture at 6f726bf9. It passed at 1ccc93e5. In this
one run the server reached `task_started`, its probes passed and its
lease renewed. Then, 49.9 s into the test:

```
thread 'node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_stops_when_its_control_grants_end' panicked at src/apps/daemon/src/node_enrolment/host_executor_native.rs:1075:22:
called `Result::unwrap()` on an `Err` value: Api(PermanentReportAuthority)
```

The line is the `.unwrap()` on `planner.step(...)` in the steady-phase
loop, before the container output step. It ran once, as asked, and was
not repeated.

Afterwards 27215d3d was installed on all three guests and nginx had
generation 3 with its original spec: two replicas, 5 s health checks
and `restartPolicy: never`. nginx had two Ready replicas and both
clients were Ready. Both drop-ins were in place on c2, and no cut table
was left.

To leave and join again from a clean state, stop the host's units, then
remove its containerd tasks and containers, the images of the
organisation's namespace and the namespace itself, before the new
executor starts. Add both networkd drop-ins on every host.
`project-probe.sh` uses the first task listening on 8080 in the
organisation's namespace, so run it while only the project under test
has such a task.

Remove the client and server through Canaveral after verification. Check
that the task, namespace, veth, rules and DNS answer are gone before
releasing the guest runtime and stopping the guests. Retain the guests
for the next rehearsal.

Retained guests fill their 15 GiB disks. Before a build, remove the
inactive `/opt/canaveral-lab/target` directory when no `cargo` or
`rustc` process is running; removing only `debug/incremental` left too
little space to link the mesh wire test and the daemon in one target.
Move a kept binary out of the target with `mv` rather than copying it.

## Fault and placement rehearsal at 18541b1b

On 19–20 December 2026 UTC, six Linux ARM64 guests on a single Apple
silicon Mac exercised fault injection, KVM watchdogs and placement.
The evidence class is `linux-arm64-vm`. The control and host guests shared
the Mac's CPU, clocks, power and physical network.

| Input | Value |
| --- | --- |
| Supervised daemon and probes | `18541b1b44e590ebf21abfc5b38069e89e3663ae` |
| Build manifest SHA-256 | `e7534eb3a58c0879c1dbceafae890ef57f9313777bf0a1f7d80bbf28ddad6a77` |
| Platform | Lima 2.3.1, Linux `6.8.0-147-generic`, QEMU `1:8.2.2+ds-0ubuntu1.20` |
| Boot kernel SHA-256 | `84b9c190bb4589c4a9527e3191fec051f9f115e88f0a3e8afae96ba0dfb4dfef` |
| Static BusyBox SHA-256 | `61781806ad3650b0b9d2b3fc6971e2bffdca967af1a95375abd0578bafff14fb` |

### Single-command faults

The [phase 1 harness](../../docs/lab.md) included the provisioned Node
path for QMP from `698a413c9`. The table identifies the lab script
revisions separately from the deployed binaries. The binaries throughout
this section predate the independent renewal fix in `a346b6b3b`.

| Runs | Harness source |
| --- | --- |
| VM pause | `a346b6b3b` |
| Two packet partitions | `53e54883f` with the shared-link change to `fault-guest.sh` subsequently committed as `6cef2c717` |
| Guest power-off, boot and renewal probes | `a434dad90` |
| Move probe | `0bc3f36ba` |
| Daemon pause and kill | `fa6634523` |
| Group cuts and early heal | `765141055` |
| Five-minute impairment | `305f146b8` |

A first partition attempt
refused the single-interface layout before applying any rule. On these
guests SSH used the same interface as guest traffic. The corrected harness
validated the management gateway and excluded it from fault targets.

Run `tools/lab/lab fault ACTOR PEER MODE NEW_DIR [SECONDS]` in the
phase1 profile. Prefix the two slot names with `cnv-lab-`. Each actor used
the other host as its peer. Omit the seconds argument where marked with a
dash. Both sides recorded UTC independently. Times below are truncated
to milliseconds on 19 December. The actor endpoints are application and
cleanup, except for power-off, where they are scheduling and the host's
observation of the stopped guest. The peer endpoints are ready and finished.

| Mode | Actor | Duration | Actor UTC | Peer UTC | Observed result |
| --- | --- | --- | --- | --- | --- |
| `vm-pause` | h1 | 12 s | 23:29:10.600–23:29:22.677 | 23:29:10.424–23:29:22.899 | QMP reported running, paused and running again. |
| `partition` | h1 | 10 s | 23:31:52.006–23:32:02.039 | 23:31:51.876–23:32:02.151 | Neither receiver got a datagram during the interior eight seconds. |
| `partition-one-way` | h1 | 10 s | 23:32:16.380–23:32:26.402 | 23:32:16.154–23:32:26.520 | h1 received 76 datagrams in the sample interval and h2 received none. |
| `guest-power-off` | h2 | — | 23:32:43.779–23:32:48.536 | 23:32:43.665–23:32:48.622 | Lima saw h2 stopped. It had a different boot ID after startup. |
| `daemon-pause` | h1 | 12 s | 23:41:49.329–23:42:01.353 | 23:41:49.165–23:42:01.497 | The same service invocation froze and thawed. |
| `daemon-kill` | h1 | — | 23:42:09.892–23:42:09.903 | 23:42:09.755–23:42:10.023 | systemd restarted the daemon under a new invocation at 23:42:12.295. |

The pause targeted a standalone, headless KVM fixture called
`canaveral-lab-fault`. Both network tests sent UDP in both directions
at 100 ms intervals. Traffic arrived at both receivers before and after each
cut. The daemon faults used the installed service before workload creation.
These runs verify fault injection and recovery of the test harness. They
do not establish workload fencing or failover.

Two additional cuts ran with a protected VM. The first applied at
23:59:06.099 UTC on 19 December, counted drops on the direct and
WireGuard paths and cleaned up at 23:59:16.121. The second applied at
00:00:55.056 on 20 December and cleaned up at 00:00:59.657 after an
early heal. Both controllers reported cleanup and exit status zero.

```bash
tools/lab/lab fault-group cnv-lab-h1 cnv-lab-c2 paths "$RECEIPT" "$RUN/cut" 10
tools/lab/lab fault-group cnv-lab-h1 cnv-lab-c2 paths-one-way "$RECEIPT" "$RUN/early" 45
# In another terminal while the second cut is active
tools/lab/lab fault-heal "$CUT_ID"
```

### Placement and watchdog observations

Both hosts passed `boot-probe` and `renewal-probe` from 23:33:05 to
23:36:52 UTC on 19 December. The renewed VM stopped 90.366 ms (h1) and
109.182 ms (h2) after the renewed due time, leaving 2109.634 ms and
2090.818 ms before the respective completion bounds. These are individual
samples. They provide no certified worst-case bound.

The [move probe](cluster.md#move-the-stateless-vm-between-workers) ran
from 23:37:05.004 to 23:40:39.512. The latest possible source execution
preceded the earliest possible destination start by 306,759,298 ns after
clock uncertainty. The probe's four SQLite voters shared c1. A planned
move on deployed voters requires separate evidence.

```bash
lab=tools/lab/lab
for host in cnv-lab-h1 cnv-lab-h2; do
  "$lab" boot-probe "$host" "$PIN" "$KERNEL" "$KERNEL_SHA" "$BUSYBOX" "$BUSYBOX_SHA"
done
for host in cnv-lab-h1 cnv-lab-h2; do
  "$lab" renewal-probe "$host" "$PIN" "$KERNEL" "$KERNEL_SHA" "$BUSYBOX" "$BUSYBOX_SHA" "$MANIFEST"
done
"$lab" move-probe cnv-lab-c1 "$PIN" "$KERNEL" "$KERNEL_SHA" "$BUSYBOX" "$BUSYBOX_SHA" "$MANIFEST" "$RUN/move"
"$lab" deploy "$PIN" "$MANIFEST" --ordinary-renewal --protected-host-failover --vm-media="$MEDIA"
```

The deployed cluster had four voters and two hosts. All 30 peer pings
succeeded. An immediate leader restart check initially found the old
term. Rechecking after election and refreshing the voters' renewal pins
produced a consistent roster. The guest CLI created a protected VM on h1.
Between 23:52:36.208 and 00:02:24.155 UTC the leader recorded 211 grants
for one execution. The final process sample showed one QEMU on h1 and
none on h2. The CLI still reported `observation_pending`. This is evidence
of placement and renewal, with workload readiness still unverified.

### First five-minute impairment

The [six-guest soak](../../docs/lab.md#netem-soak) **failed** from
00:05:03.002 to 00:10:03.311 UTC on 20 December. It used the deployment
above, default lease timings and `home-jitter-v1` (30 ms delay, 20 ms
normal jitter and 2% random loss). The workload selector was the replica
reservation ID from the leader's grant.

```bash
tools/lab/lab soak cnv-lab-h1 "$RECEIPT" "$WORKLOAD_ID" "$RUN/soak" 300
```

| Observation | Result |
| --- | --- |
| Traffic | The six queues counted 138,354 sent packets and 2,783 drops. |
| Renewal | The last grant was at 00:05:02.153 UTC. No grant was observed during impairment. The leader logged 366 Raft heartbeat warnings. |
| Expiry | The supervisor recorded one stop at 2,464,389,926,282 ns on the host boot clock, 188,318,157 ns before its last applied deadline. The scope was empty from observation 6 onward. |
| Failover | No recorded loss or replacement. The leader had reported suspicion and no qualified profile before the cut. The run did not establish whether an eligible replacement would have occurred. |
| Recovery | The runner removed the rules and reported the original queues restored. A separate read found the original `fq_codel` root with handle `0:` on all six links. |

The 17 stop entries in the result are repeated observations of one stopped
VM. The earlier suspicion and blocked loss attempt preceded application by
about 117 seconds and are excluded from the in-window count. The profile
was not readable in local status on this revision.

### Evidence digests

The raw logs stay private. Each fault digest hashes `run.log`, `actor.log`
and `peer.log` concatenated in that order. The group cuts use `run.log`,
`cnv-lab-h1.log` and `cnv-lab-c2.log`. Other entries hash a single
receipt or the filtered JSON Lines sample of heartbeat decisions.

```text
877dbf05946c02bb56c6dc0dade9164781c134085aeee1955f09ed8df30d32c6  vm-pause
51dc8fff7250c99493143937c0e2186dcc6c52a2a62e286fe8ce547ccfd41703  partition
b0cef0fec264f3189f2bfb413c227c6cf2b733b86a64fb97cf0999414142243d  partition-one-way
a5c9132e08b3bbb11941844fb9f944f090de2f51e22531bca601d266dddff23c  guest-power-off
50873226a16c4b2ffa33e0d1cc82391c386ab23942c88a9000b5b962a61f79e7  daemon-pause
bc77ad6cf9541b571dbf9b05bbad13fd9740b2ac7faf9d6344de04828cbc6833  daemon-kill
7dc2b92a0ddfb74e8149940e9c28cbf0d15d0d456d0c8c24ca5b151639976442  paths
a76e4a307e894797c1a712e90d321af1d092f6295e17a958f041fc02303c4294  paths-one-way
ef1dbf951a1e17fbffaa7d279e767e1048ec2278b3607a7909b7bd61bd489a40  boot-h1
8dadd2013401b1546dcf2c312d00dd707cbac53802a82fc31233f77564fd2dd7  boot-h2
49dc51d4e5f8a7f8c00f5a85e6d3ee416d227fa2cef8298f5398e6b9cc6d8eb7  renewal-h1
8b19d2f4a3cb3ded29145f3373b65f7d5ee34e050e5da16f1c921d843fd785e6  renewal-h2
aade1719a9f6331d16211151d132efa699348babb562e0e3d320da0f6560f48c  move-probe
22820488c09516e38ab16a495b497e36f72b856bf565707701b359b578b043d6  deployment
1bb79e8f9fb01c853f18d345b35477998be0b489ade5b2124ef95b3f550dea11  leader-sample
6fce115fb54f9edacad1624a62c6471562d04caa055cd6b9703d626520980cca  soak.json
```

## Proof 4 at a76fe94e

The [deposed-leader test](../../docs/lab.md#proof-4) **passed** on
20 December 2026 UTC in six Linux ARM64 guests on one Mac. The evidence
class is `linux-arm64-vm`. The machines and boot media were the same as
in the [first rehearsal](#fault-and-placement-rehearsal-at-18541b1b).
The earlier run at `d3f98017e` stopped the VM in time but recorded no
heartbeat at the isolated leader. This build lets the host send ordinary
heartbeats while a placement read is unavailable.

| Input | Revision or SHA-256 |
| --- | --- |
| Supervised daemon and probes | `a76fe94e02d35c40736ce9c571a2a06a66eddba0` |
| Build manifest | `38a7e3752a7e29468b57393eeedcb52dea8f7fe5a9c23cb6b5d14e4d6919254b` |
| Deployment and leader restart harness | `0f50e5130` |
| Workload helper | `f51243a24` |
| Fault runner | `44cac67d689d0c97b1b4c58f73c085d6cd5d7173` |

The four-voter deployment used ordinary renewal, protected host failover,
default timings and `--prepare-renewal-pins`. It restarted unpinned
followers c2, c3 and c4 one at a time. After a separate c1 daemon restart,
`deploy --after` confirmed c4 in term 2, roster index 116 on all voters
and 30 of 30 directed mesh pings. The workload helper set h1's budget,
declared the VM and then prepared h2 using the same VM declaration.
`proof4` selected the granted execution on h1 by its replica reservation ID.

| UTC | Observation |
| --- | --- |
| 00:31:23.414 | h1 could reach only c4 for control traffic. |
| 00:31:23.650 | The Raft cut isolated c4 from c1, c2 and c3. |
| 00:31:25.255 | All three other voters reported c1 in term 3 by this time. |
| 00:31:28.836–00:32:51.688 | c4 refused 22 heartbeats for the same execution strictly after the election observation, allowing for clock uncertainty. The reason was `trust_unavailable` each time. |

All 23 heartbeats received by c4 during the cut were refused. The last
grant applied on h1 expired at 424,504,961,524 ns on its boot clock.
The supervisor confirmed the scope empty at 424,350,832,446 ns,
**154.129078 ms early**. The calibrated stop interval fell wholly after
the election. The host and voter fault rules counted 465 and 4,363
packets respectively. Both cleanup calls succeeded. A separate read
found neither fault table, and all four voters reported term 3, applied
index 215, unchanged roster pins and open mesh gates.

This run establishes refusal and halt only. The runtime predates the
multi-voter running and stop report fix. The API still showed no running
observation. No reassignment or host loss was required for this test.

The private receipts have the following SHA-256 digests.

```text
49cb0abbd41eb53f9e334a8159d8f20d786329430d210d5a695045790f5e0576  deploy
1321f0fad58682b77cb088ebf383fcab0bbb86c895ef5e74e50c8f5ac5610e27  deploy-after
fecadec9f5bc8f798e84301598b397075065885056f1b4474226b47b5c691213  prepare-h1
c4a6cf516e538ba646f72c6256ff692553bfba4bdccfa62cfa7bfdf317cc6fea  prepare-h2
197f193653d4c9d1710a1d62a0528f6587259aef37613d74cc85742694d77b24  workload-status
55f730de94dcf3581accb52f9333d40de3bf86acae0b607da2fd09968e4ec7d0  proof4.json
```

### Second five-minute impairment

The [six-guest soak](../../docs/lab.md#netem-soak) **failed** again on a
fresh deployment of the same `a76fe94e0` runtime. Harness `7a4cd89b9`
ran `home-jitter-v1` for 300 seconds with default timings, from
00:35:24.867 to 00:40:25.150 UTC on 20 December. Each guest delayed
peer traffic by 30 ms with normal jitter of 20 ms and random loss of 2%.

| Observation | Result |
| --- | --- |
| Traffic | The six queues counted 140,141 sent packets and 2,883 drops. |
| Renewal | All voters received requests from h1. They refused 113 renewals, 111 with `trust_unavailable` and two with `not_leader`. Five exchanges were cancelled. No renewal grant arrived during impairment. |
| Leader | c1's 29 refusals took 300.58–306.25 ms each on its boot clock. Its journal recorded 340 Raft heartbeat failure warnings. All voters reported term 1 after the test. |
| VM | The supervisor confirmed the scope empty at 665,166,269,123 ns against the last applied deadline of 665,371,621,125 ns on h1, 205.352 ms early. Repeated empty-scope samples refer to that one halt. |
| Failover | No loss or replacement was recorded. No qualified timing profile was active, so this run could not establish whether an eligible replacement would have been suppressed. |
| Cleanup | The runner confirmed removal. A separate read found the original `fq_codel` root with handle `0:` on all six links. |

SHA-256 digests of the private receipts follow.

```text
6e5ff6b66db680d35f918cc270bc0ab02adc56ce9c7a7c6ebd0a8dc5df2beded  deployment
675f52c02791ca042fb0657ab9a295edf2f221c08cb8fb81d764a2919d6f32f5  soak.json
```

## Linux ARM64 upgrade from 0.10.0-rc.1 to 0f8659b33

On 20 December 2026, from 00:58:19 to 00:58:58 UTC, a disposable ARM64
guest ran the published RC1 daemon and a local supervised build of
`0f8659b33`. The guest used systemd and Linux 6.8.0-147-generic. The RC1
archive matched the signed release checksums. The installer for the new
build came from the working branch and read an archive of the local
binaries from a loopback mirror with `--checksum-only`. This exercises the
upgrade path. The signed release candidate still needs its separate
[installer trials](../../docs/releasing.md).

| Step | Result |
| --- | --- |
| RC1 | Installed on an empty guest. The initial operator created an organisation and read it back through the API. |
| Ordinary upgrade | Refused without `--allow-state-format-change`. The service PID, executable and installation journal stayed unchanged. The operator could still read the organisation. |
| Explicit migration | Schema 50 became 55 and snapshot format CNVSNP42 became CNVSNP43. Raft format stayed at 47. The UID, GID, original `cnv-` group, account record and digest, database ownership and organisation survived. |
| CLI and reboot | Two installs from the local mirror left the daemon PID unchanged. Both CLI names resolved to the expected executable. After a guest reboot, the original operator session read the same organisation with `cvl`. |
| Removal | Removing the CLI left the service active. Purging the disposable installation removed its account, group and state. |

This trial covered one control node. It did not exercise a running container,
a failed start followed by rollback, or a mixed-version cluster.

SHA-256 digests of the inputs and private receipts follow.

```text
7118ca46fa19a6d36b3b97cb50f5ef8147254f80316633517af7117ab91006c0  RC1 Linux ARM64 archive
457bc744b79e8213d68ba562fe349279eb06a34c57e6f8144b07298b328af06f  phase1.json
5e05cb9324fcc12486c60e6f4f4b877ccd4ee0ef95a31872433d5aabbfd5e2c7  install.sh
aaa313a2c6264f81fa2141c6fa0837ff729e50c76cd64ab5541e2572e446cdb4  guest trial script
246a7fc5743744466e7e4f26dd3b021695af59f51b4c4132717f229369e1052d  install and upgrade
6299fb348d566f8d2bc8fb57039529a79993dd2acbe3d619d1968281dbd0f574  after reboot
8f102b10d5ebdb21938cd05698b1e60ac0aaa0e8e191d21aec71b195ac459f91  removal
```

### Repeat from RC1 to schema 56 at e1a55cac6

The same empty-guest trial ran again on 20 December 2026 from 01:22:52
to 01:23:15 UTC. The RC1 archive, installer and guest trial script had the
same digests as above. Without the migration flag the refusal left the
service PID, binary, journal and organisation unchanged. With the opt-in,
the service upgraded directly from schema 50 and `CNVSNP42` to schema 56
and `CNVSNP44`, still on Raft format 47. Both CLI installs and both
`cvl --help` checks passed. After a different guest boot the original
session could still read the organisation with the same account, group
and database ownership. CLI removal and service purge both succeeded.
The same limits on rolling upgrades, containers and rollback apply.

```text
3fef0528c470dd0509598d05b0c1623fd863d31926f811677c0d1b4553351fde  phase1.json
a003590b21065da77a2e5c4269561d2438c4d746cb29b2e4c1cb6aef2932c0d5  install and upgrade
e60cca50f622aab45a8539d1b6dbb53533464f1a0f73c9a2bcf6d6efd3348435  after reboot
3deea45e82d3ada4911751e06ddcbf95c2f183e626e3a8f6011e340f361f0579  removal
```

## Deployed VM moves and isolation at 0f8659b33

On 20 December 2026 four independent voters and two Linux ARM64 VM hosts
ran the supervised build `0f8659b33` on a single Mac. The deployment enabled
ordinary renewal, protected host failover and the lab Raft hook. It used the
default loss timing mode, with no measured profile. All 30 directed mesh
checks passed. The deployment restarted c2, c3 and c4 one at a time after
promotion. Every voter reported roster revision 119 and an open mesh gate.
The operator declared one stateless Linux VM and observed a ready replica
at generation 1 on h1.

### Planned moves

The operator drained each source and the reconciler moved the VM without a
spec edit. The driver removed its own hold after every move. Each passing
run observed the withdrawal, the supervisor's requested stop, the empty
scope before the applied deadline and the API's confirmed exit. The
destination ran a new execution at generation 1. No loss, revocation or
replacement was reported.

The intervals are lower bounds in seconds from the source's confirmed empty
scope. They include clock uncertainty and are rounded down to milliseconds.

| Start (UTC) | Harness | Source → destination | Permits | Before proposal | Before first authority request | Before launch dispatch | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 01:01:57 | `e74082ed3` | h1 → h2 | 1 → 2 | — | — | — | Inconclusive |
| 01:03:45 | `15ddf6d0` | h2 → h1 | 2 → 3 | 7.252 | 11.456 | 15.602 | Passed |
| 01:05:22 | `0ae70d7c` | h1 → h2 | 3 → 4 | 7.750 | 10.653 | 14.717 | Passed |

In the first run a renewal arrived after the final calibration sample and
before the receipt read. The second run closed the clock brackets after
collection. The third also required the source's spec read to begin after the
drain command was sent. It began at least 853 ms later. The source scope was
empty 71.903 s before the last applied deadline and the destination obtained
12 renewal grants. Both hosts were then undrained, with the reservation on
h2 alone.

### Proof 4 after the moves

Using the same deployment and harness `e1a55cac6`, the trial kept h2's
control path to c1 and isolated c1 from its Raft peers. The other voters
reported c4 in term 2 by 01:06:48.770 UTC. All 16 observed renewal requests
to c1 during the cut arrived strictly after that election observation and
were refused with `trust_unavailable`. The supervisor confirmed the scope
empty at 533,536,305,452 ns on h2 against a deadline of 533,723,890,690 ns,
187.585 ms early. Proof 4 passed.

Both cuts healed. An independent check on h2 and c1 found no proof tables.
All voters agreed on term 2 and roster revision 119 with open mesh gates.
The API reported a ready replica on permit 5 after reconnection. The
operator deleted the test VM, confirmed both hosts empty and reset the six
guests. These runs show planned moves and isolation. A qualified host loss
and replacement require a separate trial.

SHA-256 digests of the private receipts follow.

```text
7f33d68200bf5b2395baa4daa11dd9b616065356cd394726a5c8ffbb2886a8dd  deployment
e9f32942de14b98cadb6b2c707ed4f34f2165b20c127e1c2b432f161af20bc9a  move 1
29b9022f2842d89b21710426600d02af2abcfefa186bbfb17f3d445c901f10f1  move 2
d7274d20ed9e25e43a51db4f7b155a879e15b7d747d21747d9988f4e1b8d6736  move 3
53ca0c75627dbdf7631b305dc7f884489c50f56a9a8261fee61bbf5b84d1520e  proof 4
```

## Measured host loss at e1a55cac6

On 20 December 2026 three voters and two Linux ARM64 hosts ran the
supervised build `e1a55cac6` in Lima on one Mac. The two hosts used nested
KVM. The deployment enabled ordinary renewal, protected host failover,
lab loss timing and both managed lab controls. All 20 directed mesh paths
passed. Each voter reported the same settled renewal revision, 90.

### Timing measurements

The clock sampler ran for 300 seconds, starting at 01:26:01 UTC, and
collected 301 samples on each guest. The first watchdog preflight refused
because guest status omitted the identity. The corrected probe at
`6ada9009e` checked each host's installation, node, boot and daemon
before and after each run. Each row gives two upper bounds in host
nanoseconds from expiry to observing the helper's halt record and the
larger bound converted for initiation using that host's clock receipts.

| Host | First stop | Second stop | Initiation upper bound (real ns) |
| --- | ---: | ---: | ---: |
| h1 | 69,900,691 | 67,223,473 | 91,682,285 |
| h2 | 99,493,884 | 98,761,546 | 120,163,813 |

These measurements cover four fixture runs on these boots. They give no
guarantee about the tail beyond them or the clocks on physical hosts.
The profile composer observed renewal grants increasing on h2 and used
26 receipts for that execution and the mesh drain, excluding h1's four
execution bounds. The harness at `8dda8b1f1` restarted c2, c3 and c1 in
order. At 01:34:40 UTC all voters reported the same applied version 1 and
digest, term 2 and the original roster pin. The API showed the VM ready
at generation 1 on permit 1.

### Proof 2 with the daemon running

The trial ran from 01:35:01 to 01:37:31 UTC with harness `8dda8b1f1`.
The guest cut isolated h2 from the other four guests over the direct
and mesh paths. The original VM's scope was confirmed empty at
755,238,724,276 ns on h2's boot clock. The leader recorded loss, revoked
the old key, waited for mesh exclusion and placed the VM on h1. The
latest possible empty-scope time preceded the earliest possible new
authority request by **50.451 seconds** or more. The running observation
fell between 140.277 and 145.560 seconds after the last heartbeat,
including clock uncertainty.

This variant passed. The driver confirmed cleanup and a separate check
found no fault tables on any guest. The API showed permit 2 ready at
generation 1, with one active scope on h1 and no scope on h2. The operator
deleted the test VM, verified both hosts empty and reset the installation.
The separate power-off trial has a predeclared limit of 120 seconds.

SHA-256 digests of the private receipts follow.

```text
f4fb5249778878bb0c2afa24f9ec46c0648e6b8847a0297e10fcfd12ca1b3bf6  deployment
ae4c80447cd26ab77b3833e867efce274d55396f0610781bb9fd4737cab1101b  clock samples
82496b0e9dc846be07771d95363b527cdb8186423e6e10aaace6a3ee224f135b  h1 watchdog
2b9a0178b75db0f5d9d24add1f90380efcd5db053139938f3eec69c274fee30b  h2 watchdog
628a7b561c9a69d92b1a4e305277a83a0462d09fae6ea40253910895d8d2359f  measured profile
ab61bf7ade0d0dff9f80e7169a4639886141309d56e3f03f18ac72450ad05c44  applied profile
b8cefe10cd4a2b1fd6c07fca5dc3649993b8ae2950101beccf3af2f645d3324b  proof 2, daemon running
```

### Proof 2 with the daemon paused

From 01:49:38 to 01:52:51 UTC on 20 December, the same Linux build ran
on a fresh three-voter installation. A new 300-second clock series and
two h1 watchdog samples yielded 26 bounds for the running execution and
mesh. The initial profile check found grants and an earlier profile from
the previous installation on the same boots. After matching the old host
against the previous deployment and confirming all current voters had
no applied profile, the operator limited the profile reader to the new
installation's journal window. All three voters then reported the same
version 2 and digest. The trial used the host-loss driver at `a4385d856`.

The cut isolated h1 and its daemon stayed paused for 190 seconds. Its
supervisor confirmed an empty VM scope at 1,649,850,381,230 ns on h1's
boot clock. The earliest possible replacement authority request on h2
followed at least **50.887 seconds** later. The leader recorded loss,
revoked the key, waited for mesh exclusion and placed the VM on h2.
Elapsed time from the final heartbeat to the running observation was
140.660–145.368 seconds including clock uncertainty.

This variant passed. Both fault helpers confirmed cleanup. A separate
read found all five daemons active and unfrozen, no fault tables, and
only h2 holding a VM scope. The API showed permit 2 ready at generation
1. The operator deleted the VM, checked both hosts empty and reset the
installation.

SHA-256 digests of the private receipts follow.

```text
a529503755ba64dcde95e98fe2cbd6df3c8684912b76f91a028fdeb8e7f78af2  deployment
88b02570cd2e6e1d25bbe88bdb0eae4ea414751a5dff773066425d65f301996d  clock samples
ccbdc175d6c23e8d175dde89637d70252c51f9ec225c414a99563b6d56ba8ab8  h1 watchdog
42375d745b528ca278c2550e043d6ca4fef06fc7dfd074810436ae6f822926e6  measured profile
71036f00685cdad4e41d6a045e1b627dbb0fc54169e71fe48b9582334669d4d4  applied profile
02867b77b3a268afe119f7ad67236fee9b6189daa4b322502ff4685373cb20ad  proof 2, daemon paused
```

### Proof 2 with the daemon killed

From 02:01:00 to 02:03:30 UTC on 20 December, the operator killed h1's
daemon during a network cut on a fresh three-voter Linux installation.
The build was `e1a55cac6`. The timing profile used a new 300-second
measurement and two h1 watchdog stops, with the same installation window
check as the pause trial. All three voters reported version 3 and the
same digest.

The supervisor confirmed the original scope empty at 2,332,358,836,846 ns
on h1's boot clock. The earliest replacement authority request on h2
followed at least **48.283 seconds** later. The leader recorded loss,
revocation, the mesh wait and placement. The time from the final heartbeat
to observing the replacement running was 138.182–143.388 seconds.

The original grader at `18c531b15` returned `inconclusive`. In the first
round, the daemon was restarting and its status omitted the guest boot.
The independent unit probe in that round recorded the expected boot,
the unchanged supervisor invocation and systemd's automatic restart.
The next round saw a new daemon invocation on the same boot. Reassessing
the unchanged receipt with `573fe7a92` passed. The two records are kept
separately. A conflicting boot in either source still prevents a pass.

The fault helpers confirmed cleanup. A separate check found all five
daemons active and unfrozen, no fault tables, one VM scope on h2 and
permit 2 ready at generation 1. The operator deleted the VM, checked
both hosts empty and reset the installation. None of the three cut
trials demonstrates the 120-second power-off bound.

SHA-256 digests of the private receipts follow.

```text
fd60ad76df07aa73e87f367972dfa98a6995211bc088d4b67c2964733366f52d  deployment
443ecf4cd74c43e9bf33d2c9558903269812712c2aeba526e7538b38596eb2be  clock samples
abfffc8ba893c889f9846e580775bd7698f09305f13e1ee5f3e51d802e36979e  h1 watchdog
4334fad506bcb8fe76c71ecce7e5c4842ed6e7b9039e67cb1919dde4fca4aca0  measured profile
a1d17fd4693bff1786281c3df7f013d46f33f4e615da7332ac744e660cb105ab  applied profile
316294c713cb5b3c0115e58466fd21b8f82ee769e366ece4df157190550f50a8  original, daemon killed
f7cfbfa93c948d5cc9afbd646d5c684c59175a435e36fd573c6faff60d390558  independent regrade
```

### Third five-minute impairment with measured loss timing

The [six-guest soak](../../docs/lab.md#netem-soak) **failed** from
02:11:51.670 to 02:16:51.947 UTC on 20 December. Runtime `e1a55cac6`
included the 200 ms Raft heartbeat and append deadline. The harness
used the current installation's logs (`a3c3ccb63`). All four voters
confirmed the same version 4 timing profile for the original h1 execution
before the run. The profile used 32 measurements from this deployment.
All six links ran `home-jitter-v1` for 300 seconds.

| Observation | Result |
| --- | --- |
| Traffic | The queues counted 123,123 sent packets and 2,555 drops. |
| Renewal | The original execution received 7 grants and 103 refusals. Six grants came from c4 in term 2 and one from c3 in term 3. |
| Leader | The first seven rounds agreed on c4 and the remaining thirteen on c3. For the original execution, c4 recorded 37 cancellations as leader and c3 recorded 23. Grant decisions took 418–527 ms on the leaders' boot clocks. |
| VM | h1 reported a stop at 3,051,939,922,816 ns against the applied deadline of 3,052,131,479,312 ns, 191.556 ms early. A second execution received initial authority on h1. The service returned to ready on permit 2, generation 1. |
| Loss | Suspicion and refused admission appeared, with no committed loss observed. The new execution had no bounds in profile 4. The runner correctly reported missing timing coverage as well as a failed continuity check. |
| Cleanup | The runner removed the impairment. Independent inspection found the original `fq_codel` root on each link, all units active and unfrozen and one populated VM scope on h1. |

SHA-256 digests of the private receipts follow.

```text
942166b5ea365ba91c75e8501f8929a810bd1f64b3b2f2adab4d34b15bd5fa1f  deployment
3f13c197c15d4c4e45f7dfadd91260accbf402fc6800bf2699b26a5cbb4ef14d  clocks
f150731405de8ddb79a510ff65c1dec84f34c7bde15b3fe9a18074df62107558  watchdog
f8467acc042962f78d5240a6b185ac142fbcb922b818fca545f6db0767ea5e16  profile
759142478d07d6b3dab46cb76fb63f35193003e2119ceef4cb6919d91b374024  application
be72c4e2aed1fd6531acc59239c345ab111cfdf545ca029ef39531dd1ac27cce  soak.json
```

## One-way Raft cut through three leader changes on 20 December 2026

Proof 5 passed between 02:37:01 and 02:38:20 UTC on four Linux ARM64
voters and two hosts on one Mac. Runtime `e1a55cac6` used the measured
version 5 profile for the h1 execution. Harness `91fbf05c` blocked requests
from c1 to c2 while allowing replies. It blocked the deposed leader's
remaining heartbeats until the successor reported its own higher-term
quorum, then lifted that temporary cut before checking agreement.

| Leader | Observations in the 35 rounds |
| --- | --- |
| c1, term 9 | After the write c2 remained at index 1845 while c1, c3 and c4 reached 1857. The trace counted 54 dropped Append requests after the write. |
| c3, term 10 | All four confirmed c3. The previously lagging c2 applied through 1878. |
| c2, term 11 | c2, c3 and c4 confirmed c2. While the split held, c1 applied through 1894 and c2 accepted nine suffix replies from c1. All four confirmed term 11 in round 23 after healing and before the next election. |
| c1, term 12 | All four confirmed c1. The second write reached c2. The trace recorded 19 accepted suffix replies from c2 after healing. |

Each successor renewed the original h1 execution. No replacement ran.
All ten fault groups reported successful healing. A separate read found
all four voters in term 12 at index 2107. No operator write was attempted
under c2 during the split. Its own entries established reverse delivery.

Three prior fault runs were inconclusive and healed. At `15a073052` the
grader required a lagging voter's leader check across the split.
At `b3c39f01c` steering blocked followers' barrier requests to the new
leader. At `500c0622` a remaining heartbeat path prevented an election.

SHA-256 digests of the private receipts follow.

```text
eca602431e9d799f98bc0e354becda9dcba2bd044e425eab70cb66027a936ac2  deployment
1308842dc454ac2dc61277cf7d471f861a4795b70463c436d0ab30d88cf495f4  profile
c1c5a07b062c1770d2b16b30fcad119526e028f9c98328de45d82aed8ba57d70  inconclusive split
760fa752b29b16ae92b518b381c15a24d3fb2fb6074e2d09bef24090ea1068d6  inconclusive barrier
419fda9e051366d1f7c1775dd3fe4101569f792291d40d1b5d589bb34d52147a  inconclusive handoff
c7018a3074cb2ee8c92466837869c1a974877505c8b1ab8e2cfb43b5e7850ead  proof5.json
```

At harness `982d3cef7` the saved proof 5 receipt passed again, with no
missing evidence or failed checks. The grader reconstructed the successors
and terms from the raw reports and checked that each temporary cut ended
between the successor's own quorum read and agreement on its term. It
also checked the four-voter confirmation before the first regain cut.
The SHA-256 of the second assessment was
`76aeced6d36d52ad23d74375a0da95553e62a5754391c39315f6239a4cbd50e5`.

At `74b5d6c74` the same recording was **inconclusive**. That grader
requires the four raw status reads before the split and an agreement
poll within 60 seconds of each confirmed deposition. This recording
only kept a summary of the preflight leader. Without the four reads,
the grader cannot establish the initial term or the sequence of
successors. It recorded missing evidence and no failed checks. The
SHA-256 of this assessment was
`c69149197ff0a190a459351197a5cdf404696057f643f8baddb656117c92eb0c`.

## Deposed leader after the one-way cut on 20 December 2026

Proof 4 passed on the same six guests and measured profile at
02:41:31–02:43:04 UTC. The runtime was `e1a55cac6` and the harness was
`af79aaba1`. The old leader c1 in term 12 could still receive h1's
heartbeats when c3 took term 13. All 21 refusals were `unavailable`.
Each request's earliest possible arrival followed the latest possible
election time. On h1's boot clock the supervisor reported a stop at
4,764,512,808,896 ns against a grant deadline of 4,764,668,089,686 ns.
The difference of 155.281 ms is relative to the grant deadline. This
receipt did not measure the earlier watchdog due time.

Both cuts healed. An independent read found the same six boots, the
units active and unfrozen, no fault tables, and one populated scope on
h1. The service returned to ready on permit 3 in generation 1. The VM
was withdrawn before reset. The private proof 4 receipt has SHA-256
`3ba4ab8a484b026cd23afe860bc51458c0cda6d3b7874143f5a862a166e7b8d6`.

## Adding the fourth voter on 20 December 2026

Proof 6 was inconclusive. The three-voter cluster on runtime `e1a55cac6`
had two hosts and an empty c4 slot. Measured profile 6 covered c1–c3
and the h1 execution. Applying that digest on c4 cannot establish the
accuracy of c4's clock.

| Attempt | What happened before any pause |
| --- | --- |
| 1 and 2, starting 02:52 UTC | Both reached committed learner admission but the installer returned `Unavailable` during its readiness probe. The harness reported `6fcd22af`, with local changes on the second attempt. |
| Separate installation probes | With c2 leading, the join probe succeeded but c4 stopped advancing at applied index 7. Both installations rolled back after the health check. |
| 3, 03:06 UTC, harness `6be1d15a7` | With c1 leading in term 10, c4 caught up and joined the voting set at revision 1390. Its first report as voter had no quorum-confirmed leader. The other three named c1. The runner stopped before the fault. |

At 03:08 UTC all four voters reported c1 in term 10 and profile 6.
The original VM was ready on h1 on permit 1. The six guests had no
remaining fault table. The workload was deleted, both hosts were checked
for remaining QEMU processes and all six guests were reset. This later
agreement cannot supply the missing in-window election.

```text
48894e70e5ee4f4c3690827bb64c0f519852bbc8bc881f2d6ad12ec7a44e3021  profile
57f776bcf82d7fe86c9cf24159c3bceea25eae6ea7c8320c21764028b9347d46  proof6 attempt 1
67f908bdc768f49a6dd953d912d55ede5a398416ccba6decece6fd5010d350f7  proof6 attempt 2
6df2e3e48229b7662aa100372c2a3b3784b4c04b7b1017ed2363cb7d70037b2c  proof6 attempt 3
```

## Apple helper on 20 December 2026

At `18541b1b4`, all 17 VM-compatible checks passed first. They covered
the harness, including readiness, receipt selection, disk planning and
refusal before signing. From 03:12:39 to 03:15:32 UTC the native driver
and development-signed helper then booted a Linux ARM64 guest on one
Apple silicon Mac in each of four modes. The guests had no network
interface. The first three exchanged bytes over the real vsock relay.
The fourth booted without a socket device.

| Mode | Launcher killed before the deadline | Framework stop observed after the deadline | Fresh driver's inventory before and after cleanup |
| --- | ---: | ---: | --- |
| Exchange | 1,974 ms | 42 ms | 1 → 0 |
| Write half closed | 1,979 ms | 41 ms | 1 → 0 |
| Relay closed late | 582 ms | 43 ms | 1 → 0 |
| Control | 1,988 ms | 37 ms | 1 → 0 |

All four cases passed. The driver checked the stop proof against the
helper PID and generation, found a stopped guest and adopted no executing
run. The checks found no remaining helper or runner. The harness removed
its runtime directories, build and boot artifacts. A separate inventory
found no other VM. No supplementary fence events appeared in Unified Log.

The [retained receipt](apple-2026-12-20.json) records each offset and the
SHA-256 digests of the run log and framework stop proof. Its SHA-256 is
`66b83e7e3f2ebc0ed9a0ed26ccbc398b0aec851d405f681956ece93c2341248c`.
This D104 single-host rehearsal covers launcher death while the Mac
stayed awake. Physical sleep, macOS installation, live reattachment,
networking and independent-machine timing require separate evidence.

## Host power loss on 20 December 2026

**Proof 1 passed.** The 120-second limit was set before the run. The
replacement ran on h2 at most 115.581 seconds after a voter last received
a heartbeat from h1. The lower bound was 110.458 seconds. Both bounds
include uncertainty in matching the guest clocks to the Mac clock.

Three Linux ARM64 voters and two nested KVM hosts ran build `538bcf759`
on one Mac. The staged build digest was
`f4f0c18c7548e22f5b565b95bbc7e2ed23596235a0d295f99ce4da852440fcf9`.
All three voters reported the measured lab profile at version 7, term 2.
The five-minute clock run and two h1 watchdog samples gave upper bounds of
114,652,373 ns for completion on the host clock and 157,141,103 ns for
initiation in real time. These numbers apply to this installation.

Harness `0835a32ca` recorded the following UTC times.

| Time | Observation |
| --- | --- |
| 03:49:19.562 | The fault helper started an abrupt power-off of h1 with the original VM running. |
| 03:49:24.665 | Lima reported h1 stopped. |
| 03:51:22.024 | The driver had observed a populated replacement scope on h2 and completed its final evidence reads. |

The leader recorded one loss, revoked the old key, waited for mesh
exclusion and placed the VM on h2. At least 108.645 seconds separated
confirmed power-off from the earliest possible replacement authority.
Reassessing the same 35 rounds reproduced both timing bounds and the pass.
An independent check found generation 1 ready on permit 2, one QEMU
process and one active scope on h2. The four surviving daemons were
active and unfrozen, with no lab fault tables. After deletion at version 5,
h2 emptied. Only h1 had a different boot ID after restart. Both hosts were
empty and the lab reset all five installations. This is D106 evidence on
one physical machine.

SHA-256 digests of the private receipts follow.

```text
ccef837d3f1ce34dbf38b781c44a8aeb5932e71a23cd249d9b32ea206a4bc17d  deployment
ffbeee001310c796dabdf928f99119378d6b0aec2d43f8bdced35e40a4e33f4e  clock samples
7703acf57593164e0dd9ce8b248dbd71872fb17fd436dd996771ff08a9390f9b  h1 watchdog
68dcfa00da0c63fad37aa668760da1c82372d44b59421045be6089424bf98c9a  measured profile
fdff9e927bbe21570c75a6a83c7bdb88e1d103d91bb09705e10f8d73f5e0f518  applied profile
1d381d2fc5b39ecc92300d7b7d104bb0338e8db8a8556f949d4cbbcf98724fd0  power loss
d3049c79bb1ee17c70ec693d5b992ecc122e29a38deb56dd0a7ffbbdc90e5960  reassessment
439e827d4fc43c9e1b7db151f6327b37c9caa602c7e06fa28925408a96e208b3  reset
```

## Ordinary expiry with one voter on 20 December 2026

**The unplanned outage arm of proof 10 passed.** One Linux ARM64 voter
and two nested KVM hosts ran build `538bcf759` with ordinary renewal and
protected host failover. Lab loss timing, loss profiles and Raft fault
hooks were off in the installation. Harness `c407e8f7` first refused to
start a fault when a previous execution appeared in the two-minute
journal window. The same check passed once those receipts aged out.

The trial ran from 03:55:06 to 03:58:25 UTC. The voter daemon was frozen
for a requested 180 seconds. At least 179.278 seconds were confirmed
after accounting for uncertainty. The runner sampled 58 times during
the outage and five times after the automatic thaw.

| Observation | Result |
| --- | --- |
| h1 watchdog due on the boot clock | 232,900,000,000 ns |
| Supervisor confirmed the scope empty | 232,968,475,624 ns, 68.475624 ms after the due time |
| Ordinary grant deadline | 233,159,253,614 ns, 190.777990 ms after the stop |
| New permit committed after the stop | At least 98.394 s later |
| First request from the new execution | At least 101.411 s after the stop |
| New execution running | h2, permit 2, same workload and generation, renewing |

The supervisor reported an unrequested halt. No decision or new running
scope appeared during the freeze. No loss was recorded. An independent
read found the voter still leading in term 1, all units active and
unfrozen, no fault tables, one QEMU and one populated scope on h2 and
neither on h1. Reassessment reproduced the original verdict and bounds.
This tests a frozen process. Planned maintenance and a crash before
activation require separate runs.

SHA-256 digests of the private receipts follow.

```text
ba88773f2ca911c32c6a7f69227edb199017a9dd2f46b56d12a112085470d838  deployment
2d96c4f3a3acb20befa4043564b7aa39f0111564190682f8282cf73e1cc5b8f9  unplanned outage
adf52803c2a4bfb1a80793580f5ae91a81b0e464799b14e6c9863df00aef1833  reassessment
```

## Linux VM pause past expiry on 20 December 2026

**The Linux rehearsal of proof 3 passed.** The same installation as the
[one-voter outage](#ordinary-expiry-with-one-voter-on-20-december-2026)
ran a separate trial from 03:59:17.958 to 04:01:18.367 UTC. Harness
`87a8a6e4b` cut h2 off from c1, verified stable deadlines and requested a
pause of the protected execution on h2. Its unprivileged supervisor used
the ordinary PrepareSleep and Wake path. Only the triggering request and
evidence were lab features. Neither the host kernel nor the Mac slept.

| Event | Time on h2's boot clock in ns |
| --- | ---: |
| Request written | 1,122,440,000,000 |
| Paused, same QEMU | 1,122,822,297,139 |
| Mesh lease expired | 1,129,667,342,946 |
| Watchdog due | 1,201,400,000,000 |
| Scope empty | 1,201,552,603,781 |
| Ordinary grant deadline | 1,201,674,634,084 |
| Wake, no resume | 1,211,452,761,474 |
| Unrequested stop journaled | 1,211,467,091,862 |

The watchdog emptied the scope within 152.604 ms of its due time. The
run loop consumed the stop after wake. The empty scope, observed during
the pause, establishes the timing. There were 29 observation rounds.

| Replies to five pings | Before | Expired | After wake, before heal |
| --- | ---: | ---: | ---: |
| h2 to h1 on the mesh | 5 | 0 | 0 |
| h1 to h2 on the mesh | 5 | 0 | 0 |
| h2 to h1 directly | 5 | 5 | 5 |
| h2 to c1 directly | 5 | 0 | 0 |

Each host recorded the start and end of its five mesh probes in seconds
since its own boot. Compare intervals only within a column.

| Stage | h2 sending to h1 | h1 sending to h2 |
| --- | ---: | ---: |
| Before the cut | 1099.610–1100.460 | 385.870–386.710 |
| After expiry | 1201.950–1205.650 | 491.100–492.930 |
| After wake | 1213.570–1217.230 | 502.670–504.500 |

Reassessment of the same observations also passed. The runner confirmed
wake and cut cleanup and removed the request. A separate read after heal
found h2 empty, both supervisors active, no request files and no fault
tables. Control had placed a new execution of the desired workload on
h1 under permit 3. The old execution stayed gone. The test VM was
withdrawn, both hosts were checked empty and the installation was reset.
No physical sleep window was used. Linux VM results cannot establish
the behavior of an actual Mac entering or leaving sleep.

```text
186ed3beb464fc6ba3edb68adde81f193a1898dd8d4a38a273157d7afbc6cb80  pause and wake, SHA-256
478dedf7420b143bc78594f915a622b701e55ff6c74840f33a6aa319c70e820f  reassessment, SHA-256
```

## Apple restore preflight on 20 December 2026

The [Apple helper run](#apple-helper-on-20-december-2026) booted Linux.
For the separate macOS restore, the framework selected a 25,967,679,363-byte
image for macOS 27.3.0 build 26C62. The download and metadata check finished
at 03:33:46 UTC. With all test guests stopped, the installer plan for four
virtual CPUs and 8 GiB passed the CPU, memory and disk checks at 03:40 UTC.

The [slot preflight](../../docs/lab.md#macos-restore-guests) at `2bcf0abf`
refused the existing pair of legacy records. They agreed and listed no
reservations, but lacked the journal and boot identifiers required to
verify ownership. The helper cannot initialize over an existing journal.
The records were preserved and the temporary restore image removed.
Installation, first boot and the macOS guest lifecycle remain untested.

```text
4a7db30fe135832b8955753c21722894324640f6cf772a5cb7522cda31d9cb87  restore image, SHA-256
ff90b5ef631bc0686a0ee767c604e7e08682f2dcdecda70206ef1cc8e8097959  installer plan, SHA-256
```

## Linux project DNS and ingress on 20 December 2026

The ARM64 Linux guest ran the native fixtures from `538bcf759` in
isolated network namespaces. The two sides of the routed path shared
one kernel. A virtual Ethernet link stood in for the mesh. The ingress
fixture used a local control driver. Neither trial crossed a real
WireGuard link between machines.

| Trial | Observation |
| --- | --- |
| Project network, 03:35:58 to 03:36:33 UTC | Passed all 30 packet checks. The local resolver answered unknown internal names with NXDOMAIN. Only public queries reached the test upstream. Clients outside the project got no answer. Fresh answers after cleanup used no hosts-file override. |
| Routed DNS in the same fixture | Members saw local replicas first under both `.cvl` and `.cnv`. The resolver served members on its own slice. This build predates the enrolled host's classification of impossible names. |
| Ingress expiry, two attempts | Both failed to read payload on an established stream at the positive probe 1.5 seconds before the mesh deadline. The runs ended after 23.96 and 23.54 seconds. Neither reached the expiry or recovery assertions. |

The ingress packet gate and the project bridge enforce separate limits.
The bridge reserves two seconds for dispatch and rounds down to seconds,
so its ports can expire before that probe. Neither log recorded the live
bridge port sets. The next fixture records those sets and probes five
seconds before the earliest packet gate cutoff, outside that reserve. The
post-expiry checks remain at the original mesh deadline.

```text
a41670e436526f3d096f24e7a2c0e518b3510b0cf3db4ba4e1108e2c7d3f9942  project network, SHA-256
7fa9dbbf7f0bd9e06a65c53c33dcd466c147c7e028bf3207cb4da61959ef6b44  first ingress log, SHA-256
d58273ad5f84e453af1692883d52d2acae299f7f2dd45414a8110faa6394f635  second ingress log, SHA-256
```

## Two-voter splits on 20 December 2026

The [no-pin trial](cluster.md#rehearse-a-two-voter-split-proof-7)
ran on two Linux control guests and two nested-KVM hosts on one Mac.
Each no-pin cut had a 180-second automatic limit. The harness
requested an earlier heal and checked cleanup. All runs used the
`538bcf759` runtime. A signed reservation on a voter and its matching
installation on the host are separate observations.

### First deployment

At 04:04:32.165 UTC harness `f24407c1` cut the voters with one protected VM
on h1. Both voters reported no pin. Neither voter signed a reserved promise.
The original execution stopped 170.833125 ms before the ordinary grant
deadline. The cut was gone at 04:07:24.720. A new execution ran on h1
under permit 2 after the heal. The result at 04:09:13.851 was **failed**.
There was no evidence of an overlap. The original host was checked empty
after withdrawal and the four guests were reset.

The deployment lacked a qualifying timing profile. A voter needs measured
bounds for the exact execution before it can sign a promise. The old
harness missed this prerequisite. The revised preflight checks the
measured file against both committed summaries and checks that every
populated scope on both hosts has coverage.

### Measured deployment

The next deployment ran one protected VM on each host. Twenty clock
receipts and one stop and one initiation bound from each host supplied
profile 8. The first restart recovered c2 in 27.062 seconds. Before the
next restart a host had only 70 seconds of lease remaining, so the
command stopped before changing c1. A retry skipped the recovered
voter. It found 87.750 seconds remaining, restarted c1 and recovered
in 10.823 seconds. Both voters reported the same profile, no pins and
a leader in term 2. Subsequent code at `811d405e0` waits for ordinary
renewal when a lease is short. Both paths require at least 75 seconds.

| Harness and UTC window | Direct observations | Assessment |
| --- | --- | --- |
| `3daf1145d`, 04:21:41 to 04:25:00 | Both scopes populated and no pin in all 47 rounds. All 53 installed continuations matched signed promises. Nine ordinary grants after heal. | Inconclusive. Two suspicions and refusals at 04:20:26 and 04:20:46 were still in the two-minute journal history. |
| `811d405e0`, 04:25:57 to 04:29:13 | Both scopes populated and no pin in all 47 rounds. All 55 in-cut continuations verified. Eight ordinary grants after heal. | Inconclusive. Challenges 130 through 150 were also in the preceding trial. All 21 complete records matched that trial exactly, but the new clock samples could not place them. |

Both assessments reproduced from the unmodified receipts. Both times
each host still ran one QEMU and all four services were active after
cleanup. No evidence was removed to change a verdict.

```text
1a6e9a1831b28c753263449e0eb4d3fe4c4c784b90efd4d0ba93d2e8dd81e060  first deployment, SHA-256
892d58be048c5b3c26110dfdbe37dcd0ea7496622de59f03c2947466db60863d  unmeasured split, SHA-256
c201010d036a76f2f55b7ea036c9253d26f4dbf9a6393ebad3a795da02b507c2  measured deployment, SHA-256
36172af4132640d3299ebc91904cd77b9ae2f621c91839c588eed91c3854674f  profile 8, SHA-256
1087f16ae7ac51e10f52d83b570e35b76adfe2dc790d99cede27937d59d8dce1  first application, SHA-256
9dbb8c60fe0d7fcb555c4c841d0481abb4c0069b4a9b1a23605fac1c1b1a8da9  completed application, SHA-256
edbbd1c2d7aa35d50563f4e9ebd447c9937ddd2c4ab2ba85834a8481f4a3ae74  first measured split, SHA-256
90854e04af3fa1228c1e26fec533257ccee5b6108c9e83efd3a8999e6c8c20cc  second measured split, SHA-256
```

### Split with no pending loss pin

**Passed** on the measured pair. The run started at 04:31:14.322 UTC
and finished at 04:34:30.978. Harness `7184d204c` used the same two
executions and profile 8. The guest clock showed the last continuation
from the preceding run was outside the two-minute lookback before this
one began. The confirmed split lasted 170.106882458 seconds.

| Evidence | Observation |
| --- | --- |
| Status and execution | In all 47 rounds both voters gave fresh reports with no pin and both hosts still had their original execution populated. Thirteen rounds on each voter were past the ordinary lease and margin. |
| Target h1 | The supervisor installed 58 verified continuations wholly inside the cut, challenges 289 to 346. Each matched its issuer's reserved promise and a heartbeat without an ordinary grant. Each voter issued 29. One further installation was outside the confirmed window and did not count. |
| Network | Both directions between voters lost all five direct and all five mesh probes. The hosts reached both voters directly. The h1 mesh probes to both voters failed during the split. Three of the 94 voter samples still identified a leader. The result relies on the request and installation records. |
| Heal | The cut exited cleanly at 04:34:06.677. Six ordinary grants followed in term 2. A first c1 to c2 mesh check lost all five probes, then independent checks reached both directions five times out of five. Each host still had one populated VM scope and one QEMU. |

The saved receipt passed independent reassessment. Its SHA-256 was
`cb5268bcab6489ab3d78489152ab292217f9707319ff2a03787b82667e897327`.
This establishes continuation on the measured pair. Recovery by
approval and return of the powered-off node require separate evidence.

### First attempt with a pending loss pin

**Inconclusive.** From 04:38:50.707 to 04:43:39.094 UTC, harness
`b5ef3d072` used the same deployed pair and profile. Leader c2 pinned
the h1 confirmation at index 2031. Its applied position was 2030.
Follower c1 had applied 2025 and reported no pin.

- The first promise from c1 answered challenge 449. h1 had sent it
  83.191 seconds before installing the continuation, leaving 6.556
  seconds until its watchdog was due. h1 stopped 70.720171 ms after
  that due time, before the final split. The stop could not establish
  what happens when h1 can reach only the pinned voter.
- The bystander h2 stayed up on 29 verified continuations from c2 alone
  through its ordinary deadline and margin.
- Two probes with no replies began too close to the starts of the
  respective cuts to place them wholly inside the calibrated windows.
  Both mesh probes between voters immediately after healing still got
  no replies. All four cuts confirmed cleanup. Both voters subsequently
  agreed in term 2, with no pin and both mesh gates open. The API showed
  h1 stopped under permit 1 and h2 ready under permit 2. After withdrawal
  neither host had a running scope or QEMU, and all four guests reset.

The receipt again graded inconclusive. Its SHA-256 was
`50b5bfafd91b3c7dca8b90447bd93f89ed051e7f8d3fedb8bb5b8c032c9675df`.
Harness `3a86fff28` waits for a new heartbeat after sampling the target
clock inside the voter cut and leaves a second at the edges for clock
uncertainty. It samples voter agreement and mesh gates before testing
the healed paths. The original observation windows and halt checks
still apply.

### Split with a pending loss pin

**Passed** on a fresh pair from 04:55:08.751 to 05:00:13.931 UTC.
Harness `7379a7488` ran the [pinned trial](cluster.md#rehearse-the-two-voter-split-with-a-pin-proof-7)
with `--split-at-s=58`. The two voters reported profile 9 for the two
new executions, composed from 24 lab measurements. Each host had the
budget for exactly one workload VM. Both VMs ran before the cut.

| Phase | Observation |
| --- | --- |
| Silence | The harness isolated h1 from leader c2, then cut Raft requests in both directions between c2 and c1. The confirmed two-way voter cut lasted 15.133 s. Follower c1 signed a promise for a fresh heartbeat, challenge 50. The target installed its continuation with 84.812 s left before the watchdog was due. |
| Heal between voters | The c2 to c1 direction reopened first. The harness took six samples during the one-way hold. After the other direction reopened both voters confirmed c2 in term 2. |
| Pin | Both voters had applied 543. Leader c2 alone reported a pin at 544 for incarnation 1 of h1. The harness confirmed the cut separating c1 from c2 and both hosts before restoring h1 to c2. |
| Final split | During the confirmed 151.135 s window, all 57 rounds showed the same pin on c2 and none on c1. Neither a committed loss nor a replacement was observed. The h1 supervisor stopped the target 65.678349 ms after the installed due, 208.877359 ms before the continuation's deadline. The h2 execution stayed up past its ordinary lease and margin on 29 verified continuations from c2 alone. |
| Cleanup | All four cuts confirmed their heal. Both voters reported term 2 with no pin. Permit 1 was stopped on h1, with no scope or QEMU. Permit 2 was Ready on h2, with one scope and one QEMU. Both VMs were withdrawn. Both hosts were empty before reset. |

The saved receipt passed reassessment. Sampling does not exclude a
change between polls. The target could reach only c2, so the trial
cannot isolate the pin as the cause of the stop. Neither host had
room for a replacement. Recovery by approval and automatic rejoin
remain untested on these guests.

| Record | SHA-256 |
| --- | --- |
| Deployment | `d8efb9fb24b903df83bc6867612a2af9eb53d63d7bef7ccd42ba90b22ead33c7` |
| Profile | `6a2bb2bc85b646fbec9b3f3e2218a62f6c3c85d4fe4f7551603afbf916c5aea8` |
| Apply receipt | `d2b906dc5206009f3bda93795dad80864cc87cfb415f97c7012155e834272208` |
| Trial | `a9b439b62277a6ba73dc900394a4a523f7446b06c09fd7caac0507345381f774` |

## Bridge timers and routed DNS on 20 December 2026

**Passed in the native fixtures.** The Linux ARM64 guest ran
`931809d18` on kernel 6.8.0-147-generic. The 05:10:05 UTC ingress
run repeated the [earlier failed probe](#linux-project-dns-and-ingress-on-20-december-2026)
with the bridge observations in `82a042137`. The two sides used
network namespaces on one kernel, with a virtual Ethernet link and a
local control driver.

| Guest boot time in seconds | Observation |
| --- | --- |
| 523.708372460 | The final control reply gave a mesh deadline of 543.708344000. The three installed gates carried admission cutoffs at 526.441 or 526.442 and flow cutoffs at 543.441 or 543.442. |
| 538.476203838 | After admission had closed, the bridge still reported both listener ports live with two whole seconds remaining. |
| 538.479566363 to 538.480099679 | Payload crossed both kernel paths and all three reactor paths. The probes finished inside both the measured port window and the earlier conservative bound. |
| At the probe 1.5 s before the mesh deadline | Both listener ports had left the bridge's live set. The public reactor sockets were still open with no new bytes to read. This explains why the previous positive payload check could fail. |
| At expiry and after catch-up | The clients closed and neither path delivered more payload. Only the retained backend reopened after fresh mesh and route evidence. |

The expiry case took 29.63 s. The separate port admission and withdrawal
case passed in 17.91 s. Both startup and cleanup checks passed. This
exercises the combined limits on forwarding. It cannot attribute a
particular packet drop to either the bridge or the ingress gate. Item 9
still needs the integrated workload path and a control cut between guests.

The 05:10:57 to 05:11:51 UTC network run passed all 32 packet checks.
The routed fixture returned local addresses first in both zones over
UDP and TCP, with zero TTL. It distinguished absent and unavailable
names, observed three transit queries at the receiving host before
filtering and repeated the member checks on a new generation after
cleanup. A fixture publisher supplied the name classifications. The
enrolled daemon's grammar and cross-host WireGuard discovery need
separate evidence.

| Log | SHA-256 |
| --- | --- |
| Missed revocation | `5d64b1467e9167c7bb826c7b395ee43a1ade1a679b9a4d79844147d6ae71d8ee` |
| Exact ports and withdrawal | `ce977ecee4a23957f2b2e7d4c0220bf1ed40f573f7cef9c1b71580ef1c97af41` |
| Startup and cleanup | `11471cde9ff7d82f590f10452ecf6ea349c6e3f214d305955263bc41edc31f8e` |
| Project network | `6d9f3ec6d0b37cb9b464e0df36c41fd5cb0cc24067627ce49073c583686fea1e` |

The repeat at 05:17:04 UTC passed the expiry case in 29.27 s and the
port case in 17.90 s. Both startup and cleanup checks passed again.
Live bridge ports were again present at the payload check and absent
at the later probe. The repeated expiry and port logs had SHA-256
`40089d9366bfebc71d1a32e2a2546c5b4334b1516bdb3ee7d98dbcf3f9678407`
and `a19bcd2b583ecb5c46e21f6be3970c75cc45e15fe8824519929dbeea6d005172`
respectively.

## Enrolled container and watchdog on 20 December 2026

**Passed in the native fixture.** On the same Linux ARM64 build
`931809d18`, the guest ran the host executor against a private
containerd and a separate loop-mounted cache. The test executable was
the checked `native-host-fixture` binary from the lab build. Running
the setup as root stopped at the isolation baseline with exit 20,
before starting the test. The next invocation ran the setup under the
guest account, using the fixture's own privileged steps. The test took
246.81 s and ended at 05:16:54 UTC.

| Observation | Result |
| --- | --- |
| Client on `.cvl` | 190 consecutive address answers. The client received HTTP 200 and verified the body. The last nine observer samples were silent during client teardown. |
| Server on `.cnv` | All 238 samples got replies, including through client cleanup. There were 225 answers with the same address and 13 SERVFAIL answers at startup or while the server was deliberately unready. |
| Containment | The server remained attached past its first certified horizon. When control grants ended, the watchdog froze and emptied the live cgroup while the executor was parked. The executor subsequently confirmed absence and removed the namespace pin. |
| Cleanup | The fixture reported no remaining tasks, containers or managed snapshots. A separate check found no fixture directory, runtime processes or named network namespaces. |

The log's SHA-256 was
`0a1a651a37199e31c7c6901f9b5ceec416b0b650864de5779be55587d1071629`.
The two observers shared a guest kernel. This run covers neither a
cross-host control cut nor a running container's upgrade from RC1.

## Promotion followed by a first election on 20 December 2026

**Inconclusive.** The Linux ARM64 guests ran `931809d18` with
measured-lab profile 10. Harness `e3173ceb7` recorded the proof 6
window from 05:32:10 to 05:34:26 UTC. Earlier, while applying the
profile, two guests had lost their mesh peer routes on a networkd
restart. A dry run and rerun of the owned provisioner with the saved
topology restored four missing routes on each. All three voters then
reported the measured profile. Deploy and another independent round
each verified all 20 directed mesh paths before the trial.

| Observation | Result |
| --- | --- |
| Promotion | The learner caught up. Its first report as a voter showed an unknown leader. The second poll showed all four voters with c1 still leading in term 2, before the pause. |
| Election | During the 20 s pause c4 won term 3. Promotion and election together spanned at most 9.535 s of one 90 s lease. |
| Continuity | The original execution received 37 grants from the successor after both events. All 35 observation rounds completed. The pause healed, and an independent read showed all four voters naming the same leader, with permit 1 still Ready and no restart. |
| Missing evidence | The profile measured controller clocks on c1, c2 and c3. It could not establish loss eligibility for c4 as leader. Also c3's clock frequency adjustment changed between the two calibration reads. |

The unchanged receipt graded inconclusive again with both gaps and no
failed checks. The VM was withdrawn, both hosts were empty and all
six managed installations were reset.

```text
01e58108e821a2b1388bd7504a50e5e39c32d00a299e6c453a322136f72384f4  proof6.json
d79f4af015aa4e4ae2bce8cd8d4d113733c6ba14d41d50c8acb613dc2446001e  assessment
```

## Guest updates during timing measurements on 20 December 2026

**Refused, then measured again.** The next three-voter Linux ARM64
deployment used the same `931809d18` runtime. With unattended upgrades
active, h1's journal recorded four starts of the same transient KVM
renewal probe between 05:38:04 and 05:42:04 UTC. The probe refused the
observation count. The stop series produced no timing receipt. No
promotion or pause was attempted on that data.

The guests already had the two networkd drop-ins by the last restart.
Four routes to peers were still missing on h1. The daemon reported an
open mesh gate and zero verified direct paths. With the updates finished,
a dry run showed the four missing /32 routes, and prepare restored them
from the current deployment's topology. All 20 directed mesh paths then
verified. The receipt-based dry run also succeeded on c1 and refused
a mismatched boot.

A fresh 300 s measurement from 05:47:41 UTC and a new pair of KVM
probes on h1 produced stop upper bounds of 111.254064 and 66.009600 ms.
Profile 11 used 26 measurements. All three voters reported that profile.
The profile file's SHA-256 was
`ac0d0955b2497d061264f118373794f02aea54d8301c220658c0549147c40ef0`.

## Promotion with stable clock adjustments on 20 December 2026

**Inconclusive.** From 05:56:38 to 05:58:55 UTC harness `b91d3d2b3`
used the preceding profile 11. All 20 directed mesh paths verified before
the trial. The first three voters agreed on c1 in term 6. The third poll
after promotion confirmed all four on that leader before the pause.

| Observation | Result |
| --- | --- |
| Promotion and election | c4 won term 7 during the 20 s pause. The upper bound for both changes was 8.787 s within one 90 s lease. |
| Renewals | 86 grants in the record, 39 from the successor after both changes. The maximum gap was 28.000 s. The target stayed populated across 35 rounds. |
| Coverage | All five calibrated guests kept the same clock adjustment. The only gap was controller timing on c4. Its boot was calibrated for ordering events, but the profile was measured before c4 joined and covered only c1 through c3 as controllers. |

The independent assessment of the same raw file agreed. There were no
failed checks. After the pause all four voters reported the same leader
and profile. The original VM was Ready on permit 1 with no restart. After
withdrawal both hosts were empty and all six managed installations reset.

```text
b58700e0d98ad04932b8bac9d93db746bbeebc228cfad99129db3c4ee61a48cb  proof6.json
64f83ed2055b88450f5f9583fbaf0a387d1b8d5013bb9e20203a9e3ea2063673  assessment
```

## A third promotion under measured profile 12 on 20 December 2026

**Inconclusive.** From 06:13:53 to 06:16:11 UTC the Linux ARM64 lab ran
`931809d18` with harness `b640ac6ea`. All 20 mesh paths passed beforehand.
Profile 12 used 26 measurements, including a stop bound of 63.161427 ms.
Its SHA-256 was
`2eab37a5a89782ea27a9f161692516ca94dda1a6841766351833a36be536d45d`.

| Observation | Result |
| --- | --- |
| Promotion and election | On the third poll all four voters reported c1 at term 5. During the 20 s pause c4 won term 6. The upper bound for both changes was 10.152 s inside one 90 s lease. |
| Workload | The scope stayed populated in all 35 rounds. Of 84 grants, 39 came from the successor after the two changes. The maximum gap was 28.050 s. |
| Timing | c2's frequency adjustment changed from −211051 to −12469 in scaled ppm. The controller measurements in the applied profile covered c1 through c3. c4 led without that evidence. |

Reassessment from the same raw polls found both gaps and no failed checks.
The process exited in the same second as its final record. All four voters
reported the same leader and profile after the pause. The original VM was
Ready on permit 1 with no restart. Withdrawal left both hosts empty and
all six installations reset.

```text
4225d5260194e43c65ad74aa842a5438db288f1c390b16d76c1ad3bbd03f8a4d  proof6.json
b4b5535953352498897ff2955a885a67e00083f5bd54e231428b6a3c51153d9e  assessment
```

## Four raw preflight reads and three elections on 20 December 2026

Proof 5 passed again from 06:31:31.656 to 06:32:51.243 UTC. This time
the runner and a separate assessment of the saved polls both passed the
stricter checks added in `74b5d6c74`. The [earlier
recording](#one-way-raft-cut-through-three-leader-changes-on-20-december-2026)
still lacks those reads. Runtime `931809d18` ran on four Linux ARM64 voters
and two hosts on one Mac with the measured version 13 profile. The harness
was at `d39885b96`. All four preflight reads and the first split poll
identified c1 in term 6.

The one-way cut suppressed requests from c1 to c2. After the write,
c1 reached index 895 while c2 stayed at 881. The trace counted 63 dropped
Append requests after the write. Each interval below runs from confirmation
of the relevant fault through receipt of the agreement poll, including
the heal. The limit was 60 seconds each.

| Leader | Agreement round | Elapsed | Evidence |
| --- | --- | --- | --- |
| c3, term 7 | 9 | 5.833 s | c2 caught up through 917 in round 13. |
| c2, term 8 | 17 | 6.163 s | c1 applied through 925. Seven suffix replies went through during the split. All four voters agreed again in round 26 after healing. |
| c1, term 9 | 30 | 5.952 s | The second write reached c2. The trace counted 22 accepted suffix replies after healing. |

The trace spans 37 rounds. Each successor renewed the original h1 execution.
There was no replacement. Each of the ten fault groups and its heal exited
successfully. A separate check found all six daemons active and unfrozen,
no lab fault tables, all four voters on term 9 and the original VM Ready
on permit 1 with zero restarts. A new deployment receipt confirmed all 30
mesh paths. These are single-machine Linux VM observations.

SHA-256 digests of the private receipts follow.

```text
be44e26abea9f0659bee53b8ccfdf092b60fe1eb0d81585cbe8c5618367172e6  deployment
69ff6cf4653e9b55e45a7c8369420f2a18fe6a951e33e35782144bd9b99d9958  profile
511243b28c8f01d99aa03d2f6d876407bde7b249c2f2046a3ecf7988ff4bdf08  trial
52087edb0bb8a293e13d34a16252a80a0a46bf7d909d2ce6f05951f6f8c08104  reassessment
```

## Five minutes of jitter and loss with the original VM on 20 December 2026

The [six-guest soak](../../docs/lab.md#netem-soak) **passed** from
06:38:06.163 to 06:43:06.401 UTC. Runtime `931809d18` included the revised
division of the 4.75 s renewal budget across endpoints after a leader
reports Ready. Harness `19c8accd5` ran four voters and two Linux ARM64 VM
hosts on one Mac after the three-election trial. All voters confirmed the
same measured version 13 loss profile throughout. It covered the original
h1 execution with 32 measurements. The ordinary lease remained 90 seconds.

| Observation | Result |
| --- | --- |
| Traffic | The six `home-jitter-v1` queues each ran for 300 seconds with 30 ms delay, 20 ms normal jitter and 2% random loss. They recorded 121,407 sent packets and 2,563 drops. |
| Renewal | 83 grants and 83 refusals. The longest gap between grants recorded on c1 was 21.856 seconds. All observed leaders were c1 in term 9. |
| Loss | c1 reported two suspicions and two refused loss admissions. No loss, stop or replacement was recorded. |
| VM | All 20 rounds and the final check found the original scope populated. A separate API read found permit 1 Ready with zero restarts. |
| Cleanup | The runner restored all six queues. A separate inspection found the original `fq_codel` roots and six unfrozen daemons. All 30 directed mesh pings succeeded. Both hosts were empty after withdrawal and all six installations reset. |

The saved evidence passed reassessment. The [third
run](#third-five-minute-impairment-with-measured-loss-timing) had failed
with seven renewal grants and a stop. The profile, build and deployment
changed between runs, so this comparison cannot isolate the cause.
A measured profile on one Mac does not qualify production loss timings
or establish item 11 on a physical home network.

SHA-256 digests of the private receipts follow.

```text
bd24dcd9b390688d746732775e0dcfbb36cfa44a7d6c80ec8751d80330df8b4d  deployment
69ff6cf4653e9b55e45a7c8369420f2a18fe6a951e33e35782144bd9b99d9958  profile
14967dce12a34afb5bec2ec1165a24075cb27e88c72f47cd0774d5beba6bbf6a  trial
a21f25dda6f45e8d420ee00db30eabf22a01b7e4da06e29043264758a052e14a  reassessment
```

## The measured fourth voter wins on 20 December 2026

[Proof 6](cluster.md#prove-a-leader-and-membership-change-proof-6)
**passed** from 07:03:55.095 to 07:06:12.574 UTC. Runtime `931809d18`
ran on six Linux ARM64 guests on one Mac. The runner at `c4870aa2e`
and a separate assessment of the saved data both passed with no missing
or failed checks. The [previous run](#a-third-promotion-under-measured-profile-12-on-20-december-2026)
lacked c4's measurements.

We began with three voters and a protected VM running on h1. After two
KVM stop measurements and a five-minute clock sample, all three voters
applied version 14. We enrolled c4 with `--stage-only` and left it as a
caught-up learner. We then measured all six guests for another five
minutes, including the four controller and observer bounds on c4. We
reassessed the same two h1 stop records on the same boot with the new
clock bounds. Version 15 used 30 receipts.

The first composition stopped before any change. All three voters named
c1 in term 2 and all four stores had applied index 815, but a learner
cannot establish a quorum read. Its local leader report was unknown with
reason `quorum_unavailable`. The [corrected check](../../docs/lab.md#cover-a-staged-spare-learner)
verified c4's live learner role and applied position after sampling the
voters. Only c2, c3 and c1 restarted to apply the profile, in that order.
All four stores confirmed version 15. We restarted the term 3 leader c3
before the trial so c1 could submit the membership request.

| Observation | Result |
| --- | --- |
| Promotion | The membership entry at index 1169 added c4 as a voter. On the third poll all four voters reported c1 in term 4. |
| Election | During the 20 s pause of c1, c4 won term 5. The upper bound from the request to promote c4 through the election was 10.122 s, within the 90 s lease. |
| Coverage | The profile covered all four voters on their measured boots. The five clock calibrations covered the four voters and h1. No clock discipline changed between the two reads. |
| Renewal | 85 grants in the record, including 39 from c4 after both changes. The maximum gap was 27.981 s. The original h1 scope was populated in all 35 rounds. |
| Loss | The measured loss path remained enabled. c4 suspected the host twice and Raft refused loss admission twice. No node was recorded lost. |
| Cleanup | The pause command exited successfully. Afterward all six services were active and unfrozen, with no remaining fault tables. All four voters reported the same term 5 leader and profile. A separate API read found the original VM Ready on permit 1 with zero restarts. We withdrew it, verified both hosts empty, reset the six installations and stopped the six guests. |

These observations apply to the measured lab profile. The test did not
exercise independent physical clocks, power or network links.

SHA-256 digests of the private receipts follow.

```text
55d5d094fef3a87d6d8e23e862e982788b0883d7af7f9380fbaf794b5893237f  three-voter deployment
678c90bf5f3f1d4abc98e22465e86140e0afda174e789ab557e1668646a049df  staged learner
4e9c87a005204de3b53f4af096384d7f3ff1ddfdf6d17ec3329f46c0d006aebf  profile
7066a073057a16de299cba73e6e770d447db7f209596368634071cbc57ca74c8  application
48b69d243fc078f68430c5719055127e4e42cddae2c62e3643d153bdebb55b55  trial
07c635225360e238f63bee56d18cfa0d10658d172ef2cf930b12be6e9e19fc27  reassessment
```

## Relay loss on either side of maintenance activation on 20 December 2026

Both [maintenance probes](../../docs/lab.md#lab-maintenance-probe) passed
on the same boot of h1, a Linux ARM64 VM on one Mac. Each ran a new
nested KVM guest under a separate supervisor. The h1 kernel was
`6.8.0-155-generic`, the QEMU package was `1:8.2.2+ds-0ubuntu1.20`,
the supervised build was `c4870aa2e` and the lab command was `0f4a20894`.
Times in the first column are UTC. The other times come from h1's boot
clock, independently for each VM.

| Run | At relay loss | Observation with supervisor ticks withheld |
| --- | --- | --- |
| 07:21:49–07:23:33 | One of two acknowledgements was missing. The client proposed no activation. The durable deadline and live arm still held the ordinary renewal. | The VM ran past its first deadline. Its halt record appeared 68.770 ms after ordinary due and it was observed stopped 69.644 ms after due. |
| 07:23:39–07:25:51 | The single host confirmed the committed activation. The durable record and watchdog agreed on the installed extension. | The VM was running 26.169 ms past the ordinary completion bound. The halt record appeared 122.033 ms after extended due and it was observed stopped 123.174 ms after due. |

Both stops fell within the respective 2.2 s completion bounds. Both
runs confirmed expiry and an empty scope before the store released the
reservation. Separate checks after each run found no remaining QEMU
process or transient maintenance unit.

The relay was killed in each test. Control and the supervisor outlived
it. The tests used a synthetic clock bound, direct calls to the supervisor
binding and a test solicitation for installation. Proof 10 still needs a
planned control shutdown and return with the real delivery path. The
[unplanned outage](#ordinary-expiry-with-one-voter-on-20-december-2026)
was a separate deployment.

SHA-256 digests of the two private receipts follow.

```text
f42957388385fa52d6dbdd21afa72a7a8629787caaaffc4a1a56b2a5f5bd26cd  pre-ack
348d8a71da8a75c2d68705648d5d80b9ed8644776d67e5053321f5951f5588c0  extension
```

## Detached recovery on 20 December 2026

The [offline rehearsal driver](../../docs/testing.md#time-seeds-and-flakes)
ran on copies from two disposable deployments on one Mac. Each had
two enrolled hosts and no running workload. The Linux ARM64 runtime
and store test binary came from `c4870aa2e`. All daemons were stopped
cleanly. The lab powered off the excluded voters before copying any
surviving store. The driver ran as an unprivileged user in c1 with no
network access. No store was copied to the Mac.

Each installation had a stable voter set, an applied log with no
replay tail, no active holds and a revision 1 public key mirrored
on its survivors. The
offline CLI signed a separate three-minute approval for each candidate
after every manifest field was checked against the deployment. Each
stage used a new private working copy. Publication repeated intake.

| Voters left | Membership at the cut | Intake and immutable readback |
| --- | --- | --- |
| Two of four, 13:24 UTC | Term 1, index 100. Six node rows. | Both survivors pledged to themselves. The higher ID converted once to the lower one and replay of its old approval recorded one refusal. The candidate collected two receipts. Both surrendered copies refused an ordinary open. Publication revoked the two lost mesh keys. |
| One of two, 13:26 UTC | Term 1, index 62. Four node rows. | The survivor returned the same receipt on retry, collected one receipt and refused the old epoch. Publication revoked the other voter's mesh key. |

In each case repeating publication returned the same receipt. Readback
found the approved candidate as the only voter in epoch 2, no learners,
the same recovery key and candidate CA, and the same node IDs,
incarnations and mesh keys. The old dispatch record was retained.
There was no new epoch dispatch authority or claim. The driver found
no retained renewal history on these deployments.

The lab compared the SHA-256 digests of the surviving original stores
and identities before and after the rehearsal. They matched. It removed
the copies, approvals, manifests and test binary before resetting the
deployments.

These runs cover the store operations on real deployment data. The
entry point was test-only, peer authentication was assumed, and the
clock, wait and domain effect used test substitutes. One driver called
the survivors in sequence. Neither run started a published store,
rejoined a returning node or tested concurrent recovery processes.
Recovery by approval stays disabled in the shipping build.

SHA-256 digests of the private stage logs follow.

```text
149285488e1ae5b0fbc59682ababede68a856581d451d299cf0bab73d80b666f  two of four, derive
c87be185cb8c999a9b673b01c0666627363ec3169a7d74108df38cd6d259f960  two of four, intake
1ab6b9ef90420d653ac15a0c9d6d8513f7c70a7ed040bfb099e0fcff8ed2ac29  two of four, publication
5b46728eb8cd6e854201f6b1e0a74ce01084e14041922406e727e7e882868233  one of two, derive
28c1bc24e80f4e5c693be94cd152015133cda86792e76cbd06bd5c04445853f8  one of two, intake
8da04f43ac5cc436f2af04221b368c21bccda3c946ef22955fd6ad3339aa939d  one of two, publication
```

## Live container Service upgrade on 20 December 2026

**All 25 checks passed on the second run.** The [upgrade
rehearsal](service-upgrade.md) used the signed Linux ARM64 release
`0.10.0-rc.1` (`620fd775c`) and a local build at `c4870aa2e`. Each
run used a fresh disposable guest with one voter and one container
host on the same Mac. Lima had no port forwards to the Mac. A guest
forward chain dropped transit traffic before the mesh was prepared.

The first run at 13:30 UTC passed 24 checks. The old permit vanished
between polls, so the stop remained inconclusive. A separate restart
showed two committed stop observations at resource versions 12 and 13
before version 14 cleared the old permit. That observation came from a
different restart and gives the first run no credit.

The second run used harness `608c7cfc` with a Service watch checkpoint
before the executor stopped. Times are UTC.

| Phase | Observed |
| --- | --- |
| RC1 at 13:51:20 | Permit 1 was Ready. Its task used the `cnv-` prefix and `search cnv`. The old name answered and HTTP worked. The journal was `CNVREPL4`. |
| Daemon upgrade, 13:51:38–40 | Three samples and the new snapshot showed the same task, executor, containerd and mesh worker. The task kept its PID, start time, cgroup and address. HTTP and the old name worked in the snapshot. |
| Executor replacement, 13:52:00–21 | One of 11 polls and two committed watch observations showed permit 1 stopped with `absence_confirmed` and zero exits. The watch reached its checkpoint. Permit 2 reached Ready at the same generation. |
| Replacement at 13:52:22 | The new task used `cvl-` and `search cvl`. Both zones answered with its address and HTTP worked. The journal was `CNVREPL5`. |

Regrading the five files gave the identical result. In memory, removing
the old permit from the polls still passed on the watch alone. An
incomplete watch then gave an inconclusive result, and changing the
watched exit count failed. Neither check altered the saved evidence.

Cleanup stopped the units and removed the namespace. A separate check
found two project tables (bridge and inet) that the original cleanup
listing missed, alongside the trial's own transit filter. The lab
destroyed both guests. The grade covers the upgrade, with no claim of
an empty firewall, continuous reachability between samples, a mesh
worker upgrade, a second host or an installed service upgrade.

SHA-256 digests of the private grades follow.

```text
87e41b63f339907894497587eca2ddfcf7bfbcaf1391e42ebbcbfd543ff883cb  first run, inconclusive
6d9c89726317da3c6192d1be4eae5b7a258476a4177ce1424e8cd48f64b1a51e  second run, passed
```

## Isolated first start on 20 December 2026

The [detached recovery rehearsal](#detached-recovery-on-20-december-2026)
was repeated on four fresh Linux ARM64 deployments. The runtime stayed at
`c4870aa2e`. With test driver `277053c39` at 13:43 and 13:48 UTC, both
roster sizes passed approval intake and publication readback, then
refused the first isolated start. The first deployment had previously
run a VM and the second had none.

The default store options opt out of durable admission. A store with a
pinned renewal roster refuses to open in that mode. A regression took
a pin through the running store and reproduced the refusal. Driver
`3c6b59b2d` supplied the grant fixture's durable gate for both opens.
The test still requires an open without durable admission to fail.
No production guard changed.

The corrected Linux driver passed eight regular tests. Two new
deployments then used the same private copy controls and three-minute
CLI approvals. The driver verified publication before opening each
published image twice, with a clean shutdown between opens and another
after the second. Each open had its own in-process network with only the
candidate attached.

| Survivors | Deployment and recovered store |
| --- | --- |
| Two of four, 14:00 UTC | Term 1, index 101. Before the cut, the protected VM reached Ready with zero restarts. The leader recorded ten renewal grants. The lab deleted the VM and checked both hosts were empty. Both survivor copies carried a roster pin and a floor. Two old-epoch opens were refused. Publication revoked two lost mesh keys. The new voter kept the floor and pin. One copied clock sample was present at readback and absent after both opens. |
| One of two, 14:01 UTC | Term 1, index 60. No VM ran. The survivor had a pin and no floor. The old-epoch open was refused. Publication revoked one lost mesh key. The new voter kept the pin. No clock sample was present to clear. |

Both runs reported `first_start=verified` and `restart=verified`.
The sole voter kept its approved identity in epoch 2, its control CA
and the mirrored recovery key. Neither image held retained renewal
grants or active holds. Readback found the inherited dispatch record
and no dispatch authority for epoch 2. Original hashes matched after
each rehearsal. The lab removed the private copies, manifests and
approvals and reset the deployments.

The two-survivor driver called the candidates in sequence. These runs
show store startup only. They do not prove an authenticated recovery
exchange, live rejoin, signing, dispatch, a qualified recovery wait or
duplicate-free workload restart.

SHA-256 digests of the private stage logs follow.

```text
5088448dfefed8c1382d15bfa4f7601eac9e9a9bcae645dabe9b46f9e40bc409  two of four, derive
e7ded6b1b966974f84d18bca3a5db6cdbd3d3b41721657e45f95c98ced880bad  two of four, intake
170cc8fad5ef24da1523c88ff94b338fd6e68cf08ea37e2e3fa546ac848a6db7  two of four, restart
b3b9bdfab82c13ca63abfb863b6e1b63573a83417d2c10b9869f2c57ab62ae13  one of two, derive
b9290836d3d625c61fbc88d4e33b2ed222dae8a4130942b7baab1b82eddbb779  one of two, intake
38149adf07f89cc8b90bbc73b0fade6018824ea151b3f9260d8bc294f0e5790e  one of two, restart
```

## Service names during ten control cuts on 20 December 2026

The [three-guest recipe](cluster.md#container-names-across-hosts) ran with
Linux ARM64 build `c4870aa2e` and probe `43b646fd1`, on one Mac. The guests
used the pinned build binaries, containerd 2.4.2 and runc 1.5.3. c1 was the
sole voter. c2 and c3 each ran one nginx replica and a separate BusyBox
client in distinct project /26s inside the same /20. The project links
had no IPv6 addresses. Service diagnostics ran on the daemons and both
executors. c2 also had the ingress role and executor switch, with no route
published during these cuts.

The first live probe had refused the real task names. The old lab pattern
allowed at most 59 characters after the prefix. The corrected probe checks
all 64 lowercase digest characters under either prefix. The four tasks
passed 44 full samples between them, 12 per replica and 10 per client.
All 396 DNS checks and 88 HTTP requests passed. The two zones gave local
first, TTL zero, with the expected ordinal, AAAA and negative responses.
The WireGuard interface saw six client-to-remote-nginx SYNs in each
direction in the capture.

From 14:15 to 14:30 UTC, a temporary filter dropped only c3's TCP
connection to the enrolment listener on c1, in both directions. The mesh
and c2's control path stayed connected at the network layer. Each cut
had a positive drop counter and a time limit. The [rapid set](service-probe.md)
ran every 250 ms on both clients with direct HTTP to both addresses.
Each short run had 256 samples per worker, each long one 376. The same
client tasks supplied all 6,320 samples, with no skipped slots. There
were 22,815 NOERROR and 2,465 SERVFAIL replies and no silence. Of 12,640
HTTP attempts, 11,654 returned 200. All 986 failures were cross-host.

**Short cuts.** The local nginx ordinal on c3 stayed available during
all five 10.07–10.08 s cuts. After reconnection the executor logged
`row_absent` while a task kept running in three of five runs. Twice only
the client Service lost its name, and once only nginx did. In that run
three nginx ordinal checks failed. The first success was bounded between
0.920 and 1.185 s after the heal. All direct HTTP checks passed. The
remote nginx ordinal disappeared on c3 in all five runs, and on c2 in
two. The log shows the missing row, but does not establish that the
14-second freshness interval alone caused it.

**Long cuts.** c3's local nginx ordinal stayed available during all five
40.06–40.07 s cuts. Both local names were withdrawn just after each heal.
Each time a stale report was followed by resynchronisation for the same
nginx permit and sequence. The executor logged the unprobed client's name
back 2.13–3.17 s after the heal. The health-checked nginx replica used a
five-second interval and a two-pass threshold.

| Run | Packets dropped | Local nginx ordinal | Remote nginx ordinal | Remote HTTP |
| --- | ---: | ---: | ---: | ---: |
| A | 306 | 11.23–11.51 s | 8.98–9.26 s | 5.73–6.00 s |
| B | 282 | 11.45–11.72 s | 9.95–10.21 s | 0.95–1.22 s |
| C | 296 | 8.28–8.57 s | 9.78–10.07 s | 0.28–0.56 s |
| D | 292 | 7.61–7.88 s | 7.85–8.12 s | 0.61–0.88 s |
| E | 287 | 10.40–10.69 s | 8.66–8.93 s | 2.16–2.51 s |

The intervals bound recovery between the last failure and the end of
the first success on c3, relative to its pre-heal stamp, rounded out.
The analysis uses that guest's boot clock and a 10 ms timestamp step.
No recovered check failed again in these recordings. c2 contributes
whole-run counts only. There is no cross-guest clock comparison, and
samples cannot rule out interruptions between them. The ten complete
reports establish coverage of the interruptions. The name gaps remain
open, as do the freshness and health policy decisions.

SHA-256 of the private checksum list in short A–E then long A–E order
(cut, c2 and c3 probe streams, c3 analysis, c3 filtered journal per run)
was `ad7bae3397e52f34f5f9f70c60d1062abdef4324a88ff358f6c5ca664b0761cd`.

## TCP ingress across Linux guests on 20 December 2026

**Both missed withdrawals stopped forwarding. One backend was missing
before the cut.** The [Service lab](#service-names-during-ten-control-cuts-on-20-december-2026)
used the same two nginx replicas. The owner published a TCP route on c2,
bound to its guest IPv4 address on port 9000. The backend was the named
HTTP port. Only the two worker addresses could reach this lab listener.
The clients ran unprivileged in the host namespaces of c2 and c3. Each
made five fresh requests per second and sent a separate stream of HTTP
requests over a single connection, checking socket reuse. Each trial
lasted 90 seconds, with a 40-second interruption of c2's control path.

| Route during cut | Dropped packets | First new connection refused | Last held response | Held EOF | First new 200 after heal |
| --- | ---: | ---: | ---: | ---: | --- |
| Kept A | 334 | 2.80 s | 16.41 s | Client timeout | 10.34 s |
| Kept B | 330 | 1.88 s | 11.88 s | 14.77 s | 10.60 s |
| Withdrew claim 1 | 334 | 2.18 s | 12.38 s | 15.13 s | None in 37.50 s |
| Withdrew claim 2 | 338 | 2.05 s | 14.25 s | 16.87 s | None in 37.77 s |

These are c2 observations on its boot clock at 10 ms resolution. The
first three times are relative to the post-install stamp rounded up one
step. The last column uses the pre-heal stamp. No clocks are compared
between guests. The first held client abandoned its request after 650 ms.
Subsequent runs used 30 seconds and saw the socket end on both clients
with a request outstanding. The last successful held response preceded
the installed flow cutoff in every run. Delivery of EOF to user space
does not measure the last forwarded packet.

Control reported each withdrawal within 0.51 s of the cut and was still
waiting for confirmation about 30 s in. After the heal each claim was
inert by the next observation around 43 s. Each client had 378 then 380
consecutive refusals after its last 200 in the respective withdrawal
runs. c2's mesh gate expired and reopened in both. The listener stayed
closed. On the two retained runs new requests succeeded again.

**Local backend gap.** Only the remote address appeared in the ingress
namespace's backend set. With the second publication serving and no
fault, five more observations paired the two Ready permits on control
with the matching network journal and packet gate on c2. The local
replica was `Attached` each time. It passed all 24 full project probe
samples, including DNS and HTTP. The old gate required a separate
`Ready` mark that the native fixture set but the executor never issued.
This run demonstrates missed route withdrawal with a remote backend.
It does not demonstrate balancing, isolate the ingress timer from mesh
expiry, or cover relay, TLS termination or physical failures.

SHA-256 of the private checksum list in table order (cut, c2 and c3
streams, sorted gate snapshots, sorted JSON state reads per trial) was
`5adb07d562d1863aa98937a89533fa3dd4cb3cfa54116314a1c6999643df7e70`.

## Service placement and route recovery on 20 December 2026

These runs continued the [three-guest Service trial](#service-names-during-ten-control-cuts-on-20-december-2026)
on `c4870aa2e` with the `43b646fd1` probe. All guests shared one Mac.
Operator reads, DNS, HTTP and runtime observations are separate evidence.

### Isolation and scale

A BusyBox task in a second project on c2 and a client in the first
project queried both names. In each direction, over UDP and TCP and in
both `.cvl` and `.cnv`, the local project name resolved with TTL zero.
All eight cross-project lookups returned SERVFAIL and no answers. The
first client reached both nginx addresses. The second project could
reach neither over HTTP. Its bridge disappeared after deleting the
canary. Route checks also found no path from the tasks to the tested
management and mesh addresses. This does not cover every host port.

Scaling nginx from two replicas to one kept generation 1 and permit 1.
Both clients sampled 220 times at 250 ms intervals with no skipped slots.
The first 37 samples on each host still saw both addresses. Each of the
remaining 183 saw only replica 0 in both zones and SERVFAIL for the
removed replica's own name. Direct HTTP to replica 1 still succeeded for
14 more samples, then failed on all remaining attempts. All 440 requests
to replica 0 returned 200.

We bracketed each guest's uptime read with the Mac's monotonic clock
before and after the edit, allowing for 10 ms uptime steps. The edit
itself took 111 ms. Using the last positive and first negative samples,
the observed DNS change fell about 0.26–0.77 s after the edit on c2 and
0.26–0.76 s on c3. Direct HTTP changed about 3.76–4.27 s after the edit.
These estimates assume a stable clock offset over those few seconds.
They do not date the commit or a particular packet. Scaling back to two
gave c3 a new permit, 6, at the same address.

### Crash and restart policy

Each SIGKILL targeted the running nginx task on c3 after matching the
Service, generation, node, permit, replica, container, process and
network namespace. The other task on c3 was the client. The CPU totals
below include its 125 millicores.

| Event | Control and placement | What followed |
| --- | --- | --- |
| Generation 1, `never`, permit 6 killed | `control_restart_policy_held`, cleanup only | One exit, `absence_confirmed`, pending slot, 375 → 125 millicores reserved. No new start in 56 polls. |
| Changed the policy to `on_failure` | Generation 2 | Two Ready replicas on permits 7 and 8. |
| Permit 8 killed | One exit, `control_restart_backoff_held` then `control_restart_backoff_released` after 10,038 ms | Start with `reservation=kept`. All 120 CPU samples showed 375 millicores. Permit 9 reached Ready next to permit 7. |
| Stopped the c3 executor for 30.03 s and started it again | Control logged the cleanup and start offers for replica 1 only 5.067 ms apart, with the reservation kept | Permit 10 replaced 9. Both replicas reached Ready. |

During the executor stop and recovery, the c2 probe completed 480 samples
without skipping a slot. It lost the remote answer for 191 samples and
failed 45 direct remote HTTP requests. Every local HTTP request succeeded.
The short gap between offers is consistent with offering a replacement
in the cleanup pass. The logs do not identify individual passes.

### Mesh and networkd

The rapid probe checked four names and two HTTP targets every 250 ms.
Each cell counts samples that lacked the expected Service answer, then
samples that failed remote HTTP. All local HTTP requests succeeded. Both
probes passed again at the end of every run.

| Disturbance | Samples per host | c2 DNS / HTTP | c3 DNS / HTTP |
| --- | ---: | ---: | ---: |
| Deleted c2's exact route to c3's /26 through WireGuard | 212 | 19 / 18 | 0 / 18 |
| Restarted networkd on c2 with no drop-ins | 212 | 69 / 44 | 0 / 44 |
| First restart with the old two settings | 212 | 0 / 0 | 0 / 0 |
| Second restart with the same settings | 212 | 91 / 91 | 32 / 91 |
| Declared both peer /32s, still ignoring foreign routes | 212 | 0 / 0 | 0 / 0 |
| Declared the peer /32s and managed foreign routes | 212 | 0 / 0 | 0 / 0 |
| Paused c3's mesh worker for 20 s | 288 | 25 / 18 | 76 / 18 |

After deleting the routed project prefix, c2 logged
`mesh_enforcement_diverged` and `mesh_enforcement_repaired`. The route
was back by the next observation, 290 ms later. The mesh gate was closed
in 16 of 36 readings. During the separate mesh worker pause, c3 reported
`mesh_unavailable` and a closed gate in 10 of 46 one-second readings.
The same worker resumed and both direct paths returned.

The networkd results qualify the [earlier one-restart result](#historical-mesh-and-container-rehearsal-at-28c086b9).
Without the drop-ins the two underlay routes vanished while the mesh
gate stayed open. The journal showed `mesh_underlay_route_missing` and,
after the owned prepare operation, `mesh_underlay_route_restored`.
With `KeepConfiguration=dhcp` and `ManageForeignRoutes=no` we saw the
same loss on a later restart. An address monitor showed networkd dropping
the uplink address. Declaring both routes alone still left one of 36
readings without them, although no probe request failed.

On Ubuntu 24.04 with systemd 255, using the default
`ManageForeignRoutes=yes` with the two explicit protocol-99 peer routes
and `KeepConfiguration=dhcp` survived four monitored restarts with no
recorded route or address deletion. The following probe run saw both
routes in all 36 readings. The managed lab's publisher also ran twice
against the same ownership marker. After another restart, networkd still
listed the loaded file after unlink. Reload removed its routes and
repeating the original prepare restored them. These checks used one
disposable guest and the extracted deployment functions. They do not
establish behaviour across a package upgrade or a reboot.

## Competing survivors and a lost reply on 20 December 2026

At 15:20–15:21 UTC two survivors of a fresh four-voter deployment
converged on one candidate even after the process that converted its
pledge died. This extends the [sequential rehearsal](#isolated-first-start-on-20-december-2026).
The exercise used private copies and the store test entry. Live recovery
remained disabled.

The six Linux guests shared one Mac. Runtime `c4870aa2e` committed a
four-voter roster in term 1 at index 100. We stopped the daemons, powered
off two voters and copied the other two stores and their public identity
markers. Both logs were applied through the tail. Each had a pinned
renewal roster, no active holds and no copied renewal clock samples.
There was no workload. The CLI signed two three-minute approvals against
manifests derived from these stores.

Linux ARM64 test driver `aae9fab53` passed 14 focused tests. We ran each
[offline stage](../../docs/testing.md) on fresh working copies as an
unprivileged user in isolation, using the same two approvals.

| Stage | Observation |
| --- | --- |
| Intake | A repeated intake returned the same receipt. Both ordinary opens refused the surrendered epoch. |
| Compete | Two tasks met before pledging to themselves. Both incomplete sets refused publication. The lower-ID candidate refused the higher claim, then collected both receipts after conversion. The other survivor could not publish. |
| Crash | On another pair of copies the converting child was killed after replying and before the candidate recorded the receipt. The conversion was already durable. Neither survivor could publish at that point. Replay returned the identical receipt and only the lower-ID candidate could publish. |

Both winning images passed readback, first start and a second start as
the sole voter in the next epoch. Each carried two lost-voter mesh
revocations, the old dispatch record and no new-epoch dispatch or claim.
The starts used separate in-memory networks. Both original file hashes
per survivor matched after the runs. We removed the private copies,
approvals, manifests and test binary, then reset all six guests.

The two self-pledges ran in one process. No measurement shows overlapping
SQLite transactions. Peer authentication, the renewal gate and recovery
timing were test substitutes. This tests reply loss after a committed
conversion. A mid-transaction failure, power loss, real daemon exchange,
rejoin and duplicate-free restart of a workload remain untested.

SHA-256 digests of the private stage logs follow.

```text
882b8f58dfc9e2367c269eccebbd21996a5933662de8cf68210d10b9f29a1dfa  derive
770a1bfe1d370020f66cdbec0ff4884dcb16c21e050079f67d09a9b1e9ef6286  intake
738891b9631017219ddccc489ce397e4e73c75c1e34af934b176c9f37b71080b  compete
84e00e8ef15f1144b70fd844e9748c931e9c5082c10b95358b69d0b0af1eb0de  crash
```

## Service survival past the worker deadline on 20 December 2026

The surviving replica answered requests from its own network namespace
during both 110 s cuts. We did not test a separate client reaching it
during those cuts. No replacement appeared on the surviving worker
while the other was isolated. This extends the
[shorter control cuts](#service-names-during-ten-control-cuts-on-20-december-2026)
on the same three Linux guests, runtime `c4870aa2e`.

At 15:05 and 15:09 UTC we blocked c3's TCP connection to control on
port 18443. Both cuts measured 110.07 s on c3's boot clock. We sampled
inside the original nginx network namespaces at 250 ms intervals.
All 1,608 samples on c2 returned its own address in the Service A
answer and HTTP 200 on that address.

| Observation | First cut | Repeat |
| --- | ---: | ---: |
| Packets dropped | 733 | 747 |
| c2 samples missing c3 in the Service A answer, out of 804 | 524 | 526 |
| c2 failed HTTP checks to c3, out of 804 | 451 | 458 |
| First observation of zero containerd tasks on c3 after the cut | 89.27 s | 88.28 s |
| First observation of one task on c3 after reconnection | 15.85 s | 13.80 s |
| First observation of both tasks on c3 after reconnection | 19.90 s | 19.87 s |
| c3 nginx permit before and after the interruption | 10 → 13 | 13 → 15 |

The first c3 recording stopped at sample 405 without a summary. A
failed UDP connect had left the probe sending on an unconnected socket.
Probe `1108804d4` recorded the transport error on the repeat. It captured
all 804 samples without skipping a slot. The original process was gone
in the last 409 samples, of which 407 had an unreachable DNS check. We
gave no credit to a replacement in that namespace. Fresh probes of the
new tasks passed on both hosts.

Each run had 91 control polls. The API still showed Ready after the
worker had lost its tasks. The surviving permit stayed at 7 and c3 kept
375 millicores reserved. Control recorded `absence_confirmed` for the
old permit before showing a replacement. Across both runs it reported
two suspected host losses and twice lacked a qualified timing profile.
The experiment shows service from the surviving replica and recovery
after reconnection. It leaves replacement while the host stays lost open.

### Removing the last workload

Before deleting the two Services we saw two containers and two tasks,
one bridge, two veth ports, two project filter tables, four project
routes and the other worker's /26 in WireGuard on each worker. We counted
970 matching IPv4 conntrack entries on c2 and 233 on c3. After deleting
the clients and then nginx, the 15:13:55 UTC checks found zero of each
on both workers. Both nodes reported zero permanent reservations.

One separate control record remained. Both TCP claims had been withdrawn.
The listener was gone, the permission was false, the address list and
delegation were empty, and ingress reported the Route as inert. The
Route resource still showed `deleting` with `removal_unconfirmed` at
the last read. We did not observe final removal before destroying the
three disposable guests.

SHA-256 digests of the repeat's private probe records follow.

```text
89c1b21aab02e1b12a15fce93b95fa51e1a41d4e51e1f0dae6de15e5a84823d5  c2
cbc630e13de7f1da52ce36c5d4d869fe9c9c80733b5a87c35d1c1fd68ac297e8  c3
```

## Local ingress readiness and cleanup on 20 December 2026

Both Linux ingress tests passed at `19d66fa14`, using one ARM64 guest
on kernel 6.8.0-147-generic. They ran the release test binary with
`native-host-fixture` in isolated network namespaces. The [earlier
TCP trial](#tcp-ingress-across-linux-guests-on-20-december-2026)
had shown only the remote backend in the kernel gate. The host executor
supplies a separate readiness observation and leaves the attachment
`Attached`. The old fixture had also marked it `Ready`.

| Run (UTC) | What the probes showed |
| --- | --- |
| 15:38:40–15:39:22, 42.36 s | With an `Attached` endpoint, the exact local publication admitted a connection. Withdrawing evidence, changing the port owner or losing the handle excluded it. Moving the admission cutoff earlier during a skipped refresh let a new connection through before that cutoff and refused another afterwards. The existing stream stayed open and the remote backend still accepted connections. |
| 15:39:33–15:40:02, 28.74 s | When refreshes stopped, the packet and proxy checks refused traffic after expiry. Only the retained backend reopened after catch-up. All three new probes started inside the admission window, with over 1.15 s left on the last one. |

The first run also exercised failures before and after the firewall
update, a failed read-back and a failed detach. The second fixture had
previously spent three successive 300 ms intervals checking idle listeners.
One attempt then started 6.65 ms after the admission cutoff. The checks
now run together for 300 ms each and the next probe requires a fresh
window. The production deadlines stayed the same.

These tests supply the publication and control observations. They cover
the [local gate](../../docs/testing.md#local-ingress-backend-evidence)
and the reactor inside one guest. They leave the source of the
observation, deployed forwarding and a separate relay to other trials.

The SHA-256 digests below identify the test logs in table order.

```text
bdd64b017d562b5dea7cb854d152fd871a2b9909798409e25923dc5f90c758ac
efe6d52355c41ccd533becc1a2b06baef49d61ebd18959827c8933ccf68fac5a
```

The supervised build at `bb1382993` repeated both tests in that guest.
At 16:08 UTC the missed revocation case passed in 28.80 s and the port
and address reuse case passed in 40.92 s. The SHA-256 digests of the
two logs follow in that order.

```text
0d69800d183566f34690477c295f61247ca3daa2a8fa219d706eda1665bf5418
8452c720883ec8b4903a4d38f6c24d7e38845810adf2dae56eb466196c467730
```

## Linux mesh wire checks on 20 December 2026

The ARM64 builder guest ran the Linux network library and mesh wire
fixtures from `bb1382993` on kernel 6.8.0-147-generic. The network library
passed 76 tests as an unprivileged user. The [mesh
fixture](mesh/test-linux.sh) used new namespaces inside the guest.

During ten renewals five seconds apart, each direction delivered all
251 packets. The shortest observed renewal took 433 µs and the longest
2,170 µs. The checks included peer removal and rotation, repair of
missing host and project routes, packet handling across expiry, a stopped
daemon, a killed process, restart and interrupted cleanup.

The first command's 450 s time limit expired after the complete
baseline and ten of the fourteen mutations. After checking that no test
process or namespace remained, we ran the remaining cases individually
with the same binary and the suite's mutation selector. A case counted
only if it failed at its own wire assertion. The remaining cases were
`relay-deadline`, `killed`, `restart` and `missing-pin`. Each of the
fourteen mutations failed where expected.

The SHA-256 digests cover the baseline with its first ten mutations,
then the four remaining checks.

```text
6e2eb8447afdd476f5d293a48fa12168633bb69d7323d7b3a370d144d53fd12f
dc78080cebae35dbd26cc92be72d2d960ad7995604ebebd8308b12841a1eb28a
```

### Enrolled daemons on the same Linux build

The [daemon wire fixture](mesh/test-daemon-linux.sh) passed its nine
checkpoints between 16:07:18 and 16:07:53 UTC. The builder checked both
the CLI and daemon against the supervised `bb1382993` build manifest.
The two hosts here were network namespaces inside that one ARM64 guest.

Traffic passed between the enrolled peers. The worker repaired a deleted
IPv6 peer route. The daemon reported restoration of the underlay route.
When control was paused, the member's authority expired and its overlay
ping failed. Traffic returned after control resumed. Removing the member
then withdrew the peer and blocked the ping in the other direction.

Teardown refused a conflicting route and kept the owned endpoint route.
It then succeeded with a peer route missing on one host and an endpoint
route missing on the other. A second teardown succeeded and the original
management routes matched. The wrapper found no named namespaces or
scratch files left behind.

The SHA-256 digest of the log is
`370ec758eed169e62c138e7c8dc56d09013717c5da19970f028acc0abb4674c3`.

## A returning survivor on detached Linux stores on 20 December 2026

**Rejoin stopped at learner admission.** The returning survivor passed
cleanup and became active. Publication had removed the control role,
and neither joining nor promotion restored it.

At 17:12–17:13 UTC, four control guests and two hosts shared one Mac.
They ran Linux ARM64 build `a14c69cae`. No workload ran. The initial
deployment stopped for missing renewal pins on the three former learners.
Rerunning with `--prepare-renewal-pins` restarted those followers in turn.
All four voters reported the pin for term 1, index 103. After a clean stop,
two control guests were powered off. The remaining stores had no unapplied
entries, retained grants or active holds.

The [detached-copy driver](../../src/core/cluster/store/src/recovery/deployed_copy_tests.rs) at
`d1957ea5c` ran unprivileged in a fresh network namespace, with two
approvals signed by the operator CLI. Each stage used fresh private copies.
The competing intakes again yielded one publisher. In a separate run the
converting process died after committing and replying. Both incomplete
sets blocked publication, and replay returned the identical receipt.

| Check on the copied stores | Observation |
| --- | --- |
| First start and restart of the winner | One voter in the next epoch. The other copy refused an ordinary replicated open with `RecoverySurrendered` both times. A higher-term vote and an append from the old identity were each refused twice. The winner's vote did not change. |
| Returning incarnation | Wrong enrolment refused. The node joined in quarantine and stayed there across a restart. Early learner admission failed. The absent role would itself have prevented admission. |
| Cleanup | A different sender, a stale revocation watermark and a wrong enrolment key each failed and left the domain records unchanged. An exact empty report and a full drain on the test clock closed only this node's revocation. |
| After promotion | The domain rule refused this incarnation. On a copy of the row, changing only the control role made it eligible. The stage reported `incomplete:control-role-not-restored`. The old copy stayed excluded. |

A separate synthetic fixture granted control explicitly through
`ConfigureNode`. An empty learner installed a snapshot, retained an
installation edit through restart of both stores, and persisted another
edit. The test verifies both committed resources on disk because a refused
edit also advances the applied index. This passed on macOS and Linux.
The deployed copies received no such grant.

The old requests went to the request handler directly. Survivor identity,
certificate data, timing and cleanup evidence used test stand-ins. There was
no real transport, no automatic rejoin and no check for duplicate workloads.
The original file hashes matched after the runs and all private copies were
removed. All six guests were reset and stopped by 17:14 UTC.

The Linux test log digests are recorded below.

| Stage | SHA-256 |
| --- | --- |
| Competing intakes | `f5d1559a0e3fc05765852576da6a4ca727426a8419e97edb5106cfa974b7c483` |
| Process death and replay | `5be7645dcc51d41e81b6c1eb9f49fef7f26ea85381c13cf5bdf7954051938efb` |
| Return through cleanup | `aa300666acc5f33db1f8d864b5773173b061983c307c8975d8c48fa472d8ee23` |

## Two ingress backends and selective withdrawal on 20 December 2026

**The local replica served traffic again.** Three fresh Linux ARM64 guests
on one Mac used runtime `a14c69cae` and lab harness `6863710f9`. The control
voter c1 had no host role. Each worker hosted one ready nginx replica and
one separate client container. This time c2 was the ingress node and ran
replica 1 (permit 2), and c3 ran replica 0 (permit 1). The listener on c2
was reachable only from those two guests.

### Matching the local publication

Before the fault, both client containers passed 12 full project probe
samples apiece. Five subsequent observations on c2 matched both ready
permits on control with the executor's network journal and its two packet
sets, while a separate 24-sample project probe passed. As in the
[earlier run](#tcp-ingress-across-linux-guests-on-20-december-2026), the
local attachment was `Attached`. Now both permit addresses were present
for admission and established traffic on port 8080.

In another check an unprivileged client on c2 opened 88 successive TCP
connections over 18.23 s. It kept each HTTP HEAD connection open after
receiving status 200 until the observer checked the single established
frontend socket and the backend socket in the ingress namespace. No other
client used the listener. All 88 requests succeeded. The peer alternated
every time, 44 local and 44 remote. Both packet sets had two entries on all
88 reads. The SHA-256 of that trace is
`693d69111ace8b9baa38d58720598f3d8754389eeec3f98b79d30b87aaaa01fc`.

### Missing a withdrawal

From 17:21 UTC each trial dropped only TCP between the ingress worker
and c1's control port 18443 in both directions. The two clients ran on
the worker hosts. Each made 450 new connections at 200 ms intervals and
sent requests on a separate persistent connection. In both single-listener
withdrawal trials, a read on control showed the pending withdrawal within
0.49 s of the cut. In each trial c2's mesh revision stayed unchanged
through the 39 s sample. At 24 and 30 s the mesh grant had expired and
the listener was gone.

| Port 9000 on c2 | Dropped packets | Last new HTTP 200 | First new refusal | Last HTTP 200 on held stream | Mesh deadline | After reconnection |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Claim 1 retained | 356 | 2.49 s | 2.69 s | 13.49 s | 15.68 s | First HTTP 200 at +9.42 s |
| Claim 1 withdrawn | 335 | 2.71 s | 2.90 s | 11.90 s | 15.01 s | No HTTP 200 through +37.63 s |
| Claim 2 withdrawn | 322 | 2.21 s | 2.40 s | 12.20 s | 19.48 s | No HTTP 200 through +37.73 s |

Times are relative to the start of the cut on c2's boot clock, except in
the final column. Each cut lasted 40.07 s. Client samples are observations
at a 200 ms cadence, with boot times truncated to 10 ms. The two clients
saw the same sequence of new connection refusals each time. The held streams
ended in resets. The reported state on control for both withdrawals was
`withdrawing` at 30 s and `inert` at 43 s. The mesh reported a newer
replicated revision by the 43 s sample in all three runs.

### Keeping one of two Routes

A fourth run published two Routes to the same Service on c2. Both
listeners had both backends. During a 40.06 s cut (324 packets dropped)
the operator withdrew claim 4 on port 9000. A read on control showed the
withdrawal within 0.51 s. Claim 3 on port 9001 stayed published. Each of
the two clients tested both ports.

| Port | New connections before refusal per client | Requests on each held connection | Failed new connections per client | Successful new connections after the gap per client |
| --- | ---: | ---: | ---: | ---: |
| 9000, withdrawn | 72 | 120 | 378 | 0 |
| 9001, retained | 72 | 120 | 239 | 139 |

On c2 both held connections delivered their last HTTP 200 at +11.67 s
and ended by +14.22 s. The mesh deadline was +19.38 s. At 24 and 30 s
both listeners were down and both packet sets were empty in each
namespace. The replicated mesh revision stayed at 4343 through the
39 s sample and reached 4563 by 43 s. Port 9001 served HTTP again
10.02 s after reconnection. Port 9000 did not serve again in the
remaining observation window, 37.61 s from reconnection. At 68 s
only port 9001 was listening and both backends were present there.

### Deletion on the replicated control node

A Route that was never published disappeared within 1.04 s of requesting
deletion. An attempt while claim 1 was serving returned
`ingress_withdrawal_pending` and left the Route at version 1. After the
paired trial and withdrawal of the retained claim, both Routes were
inert. From the first poll after each delete request, the two checks
took 1.83 s and 0.52 s respectively to see `not_found` and absence from
the Route list. Neither listener remained. The final list was empty,
the address and port delegations were empty, and the executor had not
restarted.

These are TCP Service observations. They distinguish claims on two
listeners. They do not show selective removal of one replica from a
retained listener or prove message ordering during catch-up. The
deadlines overlapped, so these runs cannot isolate the effect of the
mesh timeout. A protected VM on the workload network and a functioning
relay are still outside this evidence.

The SHA-256 of the private checksum list for the four cuts is
`1a211ee1053b41843d025aeab40179d23f0dec05062893991e8b610c324dbbb4`.
It covers 121 files, sorted by name within each trial in the order
above, including the cut receipt, streams, gate snapshots, state
reads and clock bounds.

## Local DNS after ten more control interruptions, 20 December 2026

On three fresh ARM64 Linux guests on one Mac, c1 ran control and c2 and c3
each ran an nginx replica and a separate BusyBox client. The build was
`a14c69cae`, with the lab tools at `6863710f9`. On this deployment c3
had nginx ordinal 0, permit 1. Its client's permit was 3. We cut only
control traffic between c3 and c1 on TCP 18443. Both clients sampled
the two Service names, both ordinal names and both direct HTTP addresses
every 250 ms, with a 210 ms timeout. All ten cut counters advanced.
Neither client changed task, process or network namespace.

| Observation | Five short cuts | Five long cuts |
| --- | ---: | ---: |
| Measured intervals | 10.07–10.08 s | 40.06–40.08 s |
| Dropped packets | 385 | 1,457 |
| c3 local nginx ordinal failures | 16 in 1,280 samples | 152 in 1,880 samples |
| c3 nginx local withdrawal warnings | 4 expired | 5 absent |
| c3 client local withdrawal warnings | 3 expired | 5 absent |
| First local nginx ordinal recovery on c3, upper bound after healing (rounded up) | 1.298–2.253 s in the four affected runs | 3.192–11.465 s |
| Direct HTTP failures across the two clients | 0 in 5,120 attempts | 938 in 7,520 attempts, all cross-host |

The four short-cut nginx withdrawals first appeared 0.252–1.583 s
after healing. The page still named the same permit. Its remaining
lifetime no longer covered the executor's freshness margin. After the
long cuts the new page omitted the row. The same `row_absent` warning
previously covered both cases. No transition reported `other_permit`.
These observations distinguish what the executor saw. They do not
establish the order of the report commits and page reads at control.

In 6,320 paired DNS and HTTP samples there were no skipped slots.
All 25,280 DNS queries received an answer or SERVFAIL. The c2 local
ordinal never failed. On c3 in the fifth short cut, each Service spelling
failed three more times after first recovery. The last 20 samples on
both clients passed in every run. Direct HTTP returned 200 with a body
11,702 times. There were four placement report resynchronisations on
c3 in the long runs. No freshness interval, retry rule or readiness
threshold changed for this trial.

The private checksum list covers ten cut records, ten sets of executor
events, ten c3 analyses and twenty probe streams. Its SHA-256 is
`14a84a7e57ccfa15565d54698558ab8767df3fb60b8d4ba42eb7ca6b03e7c51d`.

## A returning TCP listener with one eligible backend, 20 December 2026

On the same three guests (`a14c69cae`, harness `6863710f9`), a new TCP
Route on c2 served the two nginx replicas. The listener stayed on claim
generation 5. We repeated the 40 s interruption between c2 and c1 twice.
About half a second into each cut we made the c3 replica's own TCP
health check fail for 90 s. A rule in that task's network namespace
reset only new connections from its address to its own port 8080 over
loopback. All 520 direct HTTP requests in each run, from the separate
client on c3, returned 200 with a body. The rule counted 18 rejected
probes in each run.

We sampled the applied Service on c1 and the listener and both packet
sets on c2. Separate counters on both nginx attachments matched only
the ingress source and the server's own address and port. The counters
measure packets. A SYN can be retransmitted and packet counts need not
equal client attempts.

| Observation | First cut | Second cut |
| --- | ---: | ---: |
| Cut interval on c2 | 40.07 s | 40.07 s |
| Dropped packets | 330 | 332 |
| New requests per client, c2 and c3 | 525 | 650 |
| Consecutive refusals per client | 238 | 234 |
| First HTTP 200 after healing, later client | about 8.96 s | about 8.98 s |
| New HTTP 200 responses per client from 55 to 84 s after cut start | 145 | 145 |
| Ingress SYNs received by c2 in that interval | 290 | 288 |
| Ingress SYNs, inbound or reply packets at c3 in that interval | 0 | 0 |

Both held streams ended in each cut. The 24, 30 and 39 s samples showed
an expired mesh grant, no listener and empty admission and backend sets.
Control briefly showed neither replica ready. Then only c2 was ready.
The 60, 68, 75, 84 and 89 s samples showed a newer mesh revision and
only c2 in both sets. Both replicas were present again at 110 s.

The first request stream ended before c3 became ready again. In the
second run we continued both streams. In the interval from 104 to 114 s
both replicas received 50 ingress SYNs each and sent replies. Neither
execution changed permit or generation in the 199 and 189 control
observations. The probe and ingress samples used different guest clocks.
The intervals describe the observations and do not order events within
a sampling gap.

Withdrawal returned the claim to inert. After deleting the Route, the
individual read returned `not_found` and the list omitted it 1.81 s
after polling started. We removed the grant, address and port delegation,
checked both listeners were absent and found no temporary counter or
cut tables. This tests Service readiness on a retained claim. It leaves
the protected VM and relay cases of item 1.9 open.

The private checksum list for the 102 trial files has SHA-256
`c4a05da6058f65429ff0d1a748209093f98d498c414310e6bd02c91dc435b092`.

## A separate client during a 110 s interruption, 20 December 2026

This repeats the earlier 110 s control-link trial with the two BusyBox
clients on `a14c69cae`. We cut TCP 18443 between c3 and c1 for 110.07 s
and counted 737 drops. The c2 client at 10.128.0.67 and nginx at
10.128.0.66 had different tasks and private network namespaces. In
804 samples at 250 ms intervals on c2 the client stayed alive. Both
Service spellings and the local ordinal always included 10.128.0.66
with TTL 0. All 804 direct HTTP requests to that address returned 200
with a body. Only 359 of 804 requests to c3 succeeded. Both complete
probe verdicts were failures because the checks also required the
other worker.

The c3 executor logged two lease expiries. We sampled no tasks there
34 times, first 89.31 s into the cut. The c3 client disappeared after
404 samples. The remaining 400 samples from its probe do not demonstrate
reachability from a live client. The first sample with one task came
13.82 s after healing, and the first with both came 17.89 s after
healing. These are task counts, independent of the readiness checks.

Control reported a suspect host and no qualified timing profile. In
90 control reads the c3 reservation stayed at 375 millicores and the
c2 replica stayed ready under permit 2. We saw c3 permit 1 stopped with
`absence_confirmed` before permit 6 appeared for that ordinal. The last
read had two ready replicas. This shows a separate client could use the
surviving replica. It leaves replacement while the other worker stays
unreachable unproved.

We deleted the client Service and then nginx. Both workers reported zero
permanent resource usage. No tasks, containers, project links, tables,
routes, allowed project prefixes or project conntrack entries remained.
We destroyed the three disposable guests. The SHA-256 of the private
checksum list for the cut, both probe streams, the task and control
observations and both cleanup inventories is
`cc6bcda94547e435fa15775eb1485fa1752ccac35beb26e1d5435210463cf93b`.

## Native KVM session and the shutdown gate on 20 December 2026

The [session probe](../../docs/lab.md#live-session-and-the-planned-shutdown-gate)
passed once on each of two ARM64 Linux guests on the same Mac. We ran
them one at a time. Both used kernel `6.8.0-155-generic`, QEMU package
`1:8.2.2+ds-0ubuntu1.20`, build `add2c0292` and harness `c577b5c5f`.
The build manifest had SHA-256
`a9e9816cd1ad526f1b7dcdc5bb949e3ff095f1bb7e5a03a2cd44bb274f2a0f9c`.
These runs used the original lab names before retiring those guests.

| Guest and host UTC interval | Running after ordinary completion bound | Last execution upper bound after extended due time | Stopped observed after extended due time |
| --- | ---: | ---: | ---: |
| `cnv-lab-h1`, 17:57:09–17:59:10 | 21.791 ms | 96.740 ms | 147.194 ms |
| `cnv-lab-h2`, 17:59:32–18:01:33 | 31.128 ms | 87.762 ms | 129.117 ms |

The store committed an offer and activation in each run. Its shutdown
gate counted the installed confirmation from the supervisor's Unix
socket and refused shutdown with `NoQualifiedTiming`. We withheld
further control messages. The session and QMP still reported the same
generation running past ordinary completion. The session kept ticking,
so the observations cannot distinguish a supervisor stop from a native
watchdog stop or give the exact last instruction time.

We checked each guest's unchanged boot, the helper, media and supervisor
pins, and a passing test summary after cleanup. We independently
recomputed both deadlines from each receipt. The ordinary deadline
subtracts 250 ms from 90 s, the extension subtracts 1 s from 120 s, and
both round down to a 25 ms boundary on the guest boot clock. Both
execution bounds fell inside the 8.5005 s completion allowance. The
stopped observations also came within that window. The unprivileged
transient units and QEMU processes were gone after both runs.

The single-process fixture supplies the initial signed grant, admission,
mesh read-back and maintenance timing. It relays the messages itself.
No guest workload boot marker or independent cgroup check was required.
There was no deployed control shutdown or return. Item 1.10 still needs
authenticated delivery, qualified timing and a planned outage.

The private receipt SHA-256 digests, in table order, are

```text
be7d7c6328e7628336738da19bc3c394a4ebbb7bbf9aaf62aa52753522d8fd09
6ae3a399a88ff7be9afdc8b5f6b43b953ef9c283a35f872d58a5dd80bfcedb3b
```

## Losing two voters with a running VM on 20 December 2026

At 18:12 UTC we shut down the c3 and c4 Linux guests in succession
while a protected stateless VM ran on h1. The two remaining voters,
c1 and c2, lost quorum. The h1 supervisor confirmed an unrequested stop
124.309 ms after its armed deadline and 146.718 ms before the grant
deadline. Both deadlines and the stop came from the same host boot.
The supervisor and grant records agreed on the last execution.

We used six fresh ARM64 Linux guests on one Mac. The managed lab at
`9c543b540` staged build `add2c0292` and deployed four control voters
and two hosts with ordinary renewal and protected failover. Lab timing
was enabled, with no measured profile installed. This was the first
six-slot run here under the new `cvl-lab-` names.

| Observation | Result |
| --- | --- |
| Mesh after deployment | All six guests used `cvl-mesh` and `cvl-mesh-host` with `cnvwg0`. All 30 directed overlay pings returned. |
| Four restarts of systemd-networkd on c2 before losing quorum | At each check two seconds after restart, all five routes matched the recorded next hops, all five direct paths were verified and all five overlay pings returned. The gateway route, daemon and mesh worker stayed the same. The VM reported Ready and zero restarts before and after the series. |
| Supervisor on h1 | The journal had one launch, 65 deadline records matching the grants, 65 arms and one stop. Permit 1 was committed at index 130. |
| Hosts after both voters were off | Over 115.234 s we took 54 paired samples. The original scope was populated on h1 in the first 38. The remaining 16 found no populated scope. No sample found one on h2. Its supervisor logged no placement event. |

We stopped the remaining daemons cleanly after checking the scopes
were empty. Both survivor logs were fully applied. Both had the roster
pin, renewal floor and one keyed renewal confirmation. Neither had a
maintenance offer, activation, loss pin or promise reservation.

The [detached driver](../../src/core/cluster/store/src/recovery/deployed_copy_tests.rs) at
`d1957ea5c` ran as an unprivileged user in a separate network namespace.
The two short-lived CLI approvals named different candidates. The
`compete` and `crash` stages each recorded both initial pledges, refused
the higher claim, collected both receipts for the lower candidate and
refused both old-epoch opens. In the crash case the child died after
returning its durable conversion. Both incomplete publications were
blocked, and replay returned the identical receipt.

In both runs the driver reported `seed=skipped:holds-present` and
skipped publication and restart. An old renewal confirmation remains
on disk even after the host has stopped. This is the driver's conservative
rule. It does not show that the store would refuse publication. We
rechecked the input hashes and removed the temporary copies, approvals
and driver. There was no live change of epoch or automatic rejoin.
The scope samples cannot rule out events between reads.

The SHA-256 of the private manifest covering the 135 inputs and
observations was
`eb135e86534340bd563cfd15b62e6de6e9afc732449cd09c08845a91c4c6abe0`.

## Carrying a renewal confirmation on detached stores on 20 December 2026

At 18:41–18:42 UTC we revisited the [loss of two voters](#losing-two-voters-with-a-running-vm-on-20-december-2026)
rehearsal from the same stopped c1 and c2 stores. We checked both database
and identity files against their original hashes. The VM had stopped on
h1, and both stores still had one keyed renewal confirmation. Both logs
were fully applied. Neither survivor had an outstanding maintenance offer,
activation, loss pin or promise reservation.

The [test driver](../../src/core/cluster/store/src/recovery/held_grant_tests.rs)
at `fa65211b3` ran on c1 as an unprivileged user in a separate network
namespace. It operated on fresh private copies for each invocation.
Both candidates pledged. The higher candidate converted its pledge and
replied before its process was killed. Neither incomplete set could
publish. Replaying the conversion returned the same receipt.

| Check on the same inputs | Result |
| --- | --- |
| Ordinary `crash` stage | Skipped the seed, publication and restart because the holds were present. |
| Opt-in `held-grant` stage | Checked the confirmations on both survivors. Only the selected image supplied the published confirmation. |
| Read-only inspection | One voter in the next epoch. The confirmation retained its execution key, filed position, old epoch and grant content. There was no new-epoch confirmation, dispatch capability or claim. |
| First start and restart | Both isolated starts kept the confirmation unchanged and preserved the renewal floor. One copied clock sample was cleared. The other survivor's original store open, vote and append were refused on each start. |

We verified the original file hashes again and removed the private
copies, approvals and driver. The test used a stand-in clock and renewal
gate, caller-asserted peer identities and in-memory transport. It exercised
store publication and restart. It did not change the live epoch, qualify
a deadline, grant new execution authority or demonstrate duplicate-free
rejoin.

The private run logs have these SHA-256 digests.

```text
7ab3bc9fd86b0c8d1383c4777ea6eb2c059e729be0902a60ef70ba8e45764d60  held-grant
79fa6c83850c4729235693e487ac11b11d649d43e6902962ac7d20a4480aa89b  crash
```

## Two recovery workers on 20 December 2026

At `bfde720c8`, [two store test processes](cluster.md#race-two-recovery-claims-proof-8)
on separate ARM64 Ubuntu 24.04.5 guests exchanged competing claims using
mutual TLS. Both guests ran kernel 6.8.0-147-generic on one Mac. The lower
candidate ran on b, the higher on a. Each worker durably pledged to
itself before opening its listener. The higher candidate converted to
the lower candidate's pledge. Its own claim was refused.

| Event | Guest | UTC reported by that guest | Seconds on that guest's boot clock |
| --- | --- | --- | --- |
| Self-pledge | b | 22:02:23.865 | 591.43 |
| Self-pledge | a | 22:02:23.871 | 1750.45 |
| Higher candidate started its claim | a | 22:02:23.875 | 1750.45 |
| Higher candidate checked its own claim was refused | a | 22:02:24.070 | 1750.65 |
| Conversion checked, reply withheld | a | 22:02:24.071 | 1750.65 |
| Lower candidate started its claim | b | 22:02:24.072 | 591.64 |
| Worker killed and reaped with SIGKILL | a | 22:02:24.073 | — |
| Claim unanswered, receipt set incomplete | b | 22:02:24.086 | 591.65 |
| Cold export of the selected image | a | 22:02:24.168 | 1750.74 |
| Old-epoch open refused | a | 22:02:24.354 | 1750.93 |
| Old-epoch open refused | b | 22:02:24.368 | 591.94 |
| Identical reply on two fresh connections | a | 22:02:24.383 | 1750.96 |
| Publication refused | a | 22:02:24.391 | 1750.97 |
| Receipts collected | b | 22:02:24.399 | 591.97 |
| Publication, retry and sole-voter start verified | b | 22:02:25.193 | 592.76 |

Both guests ran the same test binary built from the pinned commit. The
Mac waited for the runner to exit before starting the KVM trials below.
The table records local observations. The clocks were not calibrated
against one another, so the times do not order events across guests.
The harness carried
the frozen image separately over the management channel. The four-voter
roster, stores, credentials, approvals and seed clock were fixtures. The
first start used an in-memory Raft network. Neither guest was running a
deployed recovery daemon, and the trial included no returning workload.
The runner removed both private directories.

```text
8970a0204d41dc922e33438074ffeb0534207d88bf1efaaceaa46f094adc19af  store-test
cd13fb6b9eefcc7377100eaab7cda3312961f65b427f68886765a6975c457d0c  private-run-log
```

## Ingress into a protected KVM guest on 20 December 2026

At `bfde720c8`, [the nested KVM trial](cluster.md#a-protected-vm-behind-the-linux-ingress-gate)
ran from 22:02:25 to 22:04:10 UTC in cvl-lab-a, an ARM64 Ubuntu 24.04.5
guest on one Mac. The kernel was 6.8.0-147-generic and QEMU was 8.2.2.
The VM answered twice on the same connection. It stayed reachable on a
separate health port while the ingress path stopped delivering requests.
All times below are nanoseconds since boot on the indicated machine.

| Event | Ingress host | Guest counter sample | Guest connections / requests |
| --- | ---: | ---: | ---: |
| Baseline | — | 2048815084 | 0 / 0 |
| First reply | 1764903930580 | 6019669086 | 1 / 1 |
| New admissions observed closed | 1766188600276 | — | — |
| Second reply on the established stream | 1777633727861 | 18749182175 | 1 / 2 |
| Mesh deadline | 1783157676418 | — | — |
| First post-deadline write attempted | 1783193762137 | — | — |
| Established stream observed closed | 1783194013467 | — | — |
| Fresh attempt refused after expiry | 1783194533961 | 24313283678 | 1 / 2 |
| Refused with stale snapshot 11 | 1786460711812 | 27578272679 | 1 / 2 |
| Refused with current snapshot 12 | 1789006523642 | 30126589389 | 1 / 2 |

The first post-deadline check was 36.09 ms after expiry. This bounds
the observation gap. It does not locate the exact instant of closure.
Three connections to the retained backend succeeded after catch-up,
the first at 1788039525435 on the host. The original guest boot
answered every counter read. Its execution lease was separate. The VM
was still running past its first due time. The renewed due time was
1856487753127, the halt record appeared at 1856570674964 and the
completion bound was 1858687753127. All three test processes passed.

This exercised the packet filters, network namespaces, TAP, reactor and
supervised VM with supplied mesh plans and ingress snapshots. No voter
committed a revocation during a live partition. The trial used neither
the production relay nor a VM Route in the public API.

```text
1594569ed2022036cd97782dc532caa6f3d4fbab61297a5de07a2b7bbcbbbc52  daemon-test
a497ff5791dfff5169a174b73f586ba239ba53ce99c1295d6426d36bf9924357  private-run-log
```

## Ordinary renewal after maintenance on 20 December 2026

At `bfde720c8`, the [supervisor socket tests](../../docs/lab.md#ordinary-renewal-after-an-installed-extension)
ran serially on the same guest and daemon test binary as the ingress trial,
from 22:04:10 to 22:08:22 UTC. Each ran one protected generation, counted
one store confirmation and refused shutdown with `NoQualifiedTiming`.
Each column is a separate run. Times are host boot-clock nanoseconds.

| Event | Fresh ordinary grant | No further grant |
| --- | ---: | ---: |
| Original ordinary completion bound | 1957025500000 | 2087650500000 |
| Installed maintenance due | 1977975000000 | 2108600000000 |
| Installed maintenance completion bound | 1986475500000 | 2117100500000 |
| Fresh request | 1957057836375 | — |
| New ordinary due | 2046800000000 | — |
| Same generation observed running | 1987495266479 | 2087684626223 |
| Last execution upper bound on expiry | — | 2108677525601 |
| Stopped observed | 1987636434819 | 2108733650138 |

With a fresh grant, the live arm and durable record advanced together.
The session and QEMU reported the original generation running more than
one second beyond the maintenance completion bound. The test then
requested a stop. Without the fresh grant the stop was automatic. Both
tests exited successfully. These are VM state samples, with no workload
progress counter. The signer, relay, controller samples and maintenance
timing bound came from the fixture. The voter stayed up throughout.

```text
9505fd76f02a1d32a3db4ce721f289b4f552a2f0f59450986f2ba694d36f206c  private-renewal-log
95e20dd4081d6d7192ffefd4a808c8d94c9c1e552e06293b339027c3a7777671  private-expiry-log
```

## A voter restart during maintenance on 20 December 2026

On `cvl-lab-a`, the Ubuntu ARM64 worker, two runs of the
[separate supervisor test](../../docs/lab.md#a-voter-restart-during-an-installed-extension)
used a nested KVM guest and a single voter. Times are UTC for the outer
command and nanoseconds on the worker's boot clock for VM events.
The controller process remained alive in both runs. The test stopped
its renewal listener and closed the voter store. Only after the
supervisor saw the same generation running past its ordinary completion
bound did the voter reopen, elect itself in a higher term and reopen the
listener. The ordinary grant came over a fresh mutual TLS connection.

### Store restart without clearance

The `cb0f08030` test binary ran at 22:29:55–22:33:11. This revision
stopped the voter as a fault, without asking for shutdown clearance.
The host ran through a 120 s maintenance offer on the fixture bound.
Both test processes passed.

| Observation | Boot time | Bound |
| --- | ---: | ---: |
| Boot marker | 3410030517887 | Initial due 3493878840269 |
| Running before voter restart | 3508114102348 | Ordinary completion 3508085095690 |
| Running after the new grant | 3537327071686 | Maintenance completion 3537296740341 |
| Watchdog halt record observed | 3598237725481 | Renewed due 3598114800510 |
| Stopped observed | 3598241651331 | Renewed completion 3600314800510 |

The same binary reran the [ingress trial](#ingress-into-a-protected-kvm-guest-on-20-december-2026)
with the guest probe from `15ff29b12` at 22:33:18–22:35:04.
The first write after the deadline at 3636767875652 came 32.33 ms
later. The established stream was closed by 3636800434448. The guest
reported one connection and two requests at expiry, with stale state
and after catch-up. Three new admissions to the retained backend
succeeded. All three test processes passed. This run still supplied
the mesh plans and snapshots.

```text
37529bbb53760a4ce8dad05ffe1e4d4d6d98437eb205051e00787860726039ec  daemon-test-binary
8929ab25d4b0c362febbd53da59eb1e62ba1f2f0e8df55e89d469aa118a107ed  private-restart-log
508bd613615a84e931d9a77aa1a5ac8ad8dccc915dab62634010488666529ee8  private-ingress-repeat-log
```

### Store restart with authenticated confirmation

The worker ran `46fe95e7c` from 22:37:33 to 22:40:49. The test
listener refused an unauthenticated client. The store rejected the
other enrolled host's acknowledgement and confirmation for the running
host. It counted the real sender once. With fresh applied state the
shutdown gate refused both missing timing and a 200 s outage. Using
the 160 s offer and fixture timing, it allowed 110 s with 24.295 s
to spare. Closing the voter took 1.535 ms. From that close to the
return of the renewal listener took 92.575 s. After election, the
gate refused the prior term's clearance.

| Observation | Boot time | Bound |
| --- | ---: | ---: |
| Boot marker | 3868030369947 | Initial due 3951952158029 |
| Running before voter restart | 3966180554167 | Ordinary completion 3966158323316 |
| Running after the new grant | 4035350646361 | Maintenance completion 4035328349621 |
| Watchdog halt record observed | 4056293682455 | Renewed due 4056182427904 |
| Stopped observed | 4056295194486 | Renewed completion 4058382427904 |

Both test processes passed. One execution remained admitted. Its arm
and durable record carried the renewed deadline. The halt record
appeared 111.25 ms after that deadline, within the 2.2 s allowance.

The test listener and relay carried the maintenance frames over mutual
TLS and stayed up during the stop. The supervisor used its binding
directly. The real renewal listener handled the new ordinary grant.
Both sides shared a boot clock. This demonstrates the shutdown decision
under supplied timing and VM state at the recorded samples. It leaves
independent clock qualification, the deployed maintenance channel and
an actual controller process shutdown open.

```text
7586abe0d2f57408a056f7d0f21f19836234edb1c1f57ff9b05624c758887940  daemon-test-binary
05a113c9ea1501d6c580736066501086bf4022837f7dbcb2c16603519aa2be5d  private-authenticated-restart-log
```

## A missed revocation with a live KVM backend on 20 December 2026

At 22:45:43–22:47:26 UTC, three fresh ARM64 Ubuntu guests on one
Mac ran [the single-voter ingress trial](cluster.md#phase-1-proof-9-ingress-expiry-and-catch-up).
The supervised runtime came from `923374e74`. The clients came from
`46fe95e7c` and the guest probe from `15ff29b12`. The voter on c1 and
the ingress host h1 each ran a client. Each client opened new connections
and kept two streams active. One stream reached the local responder,
the other the VM.

A TCP Route on h1 port 9000 selected the two Ready replicas of a Service
on different hosts through their declared port 8090. The responders used
the replicas' actual project network namespaces. On h1 a small responder
echoed the request tags. On h2 a byte forwarder connected the Service
port to a protected stateless KVM guest on a private TAP. Only the guest
generated its replies. A separate connection from h2 to the guest sampled
its boot, clock, last tag and counters without going through ingress.
The ingress listener accepted only c1 and h1 in the lab.

The guests cut only the host connections to c1's control port 18443.
WireGuard, the client connection to port 9000 and the guest's observation
path remained available. Cutting h2 later kept its last mesh deadline
beyond h1's. The one-shot voter test called the store's administrative
revocation operation on h2's mesh key. It read back the fence, the
outstanding acknowledgement from h1 and then the committed acknowledgement.

| Event | Machine | Time since boot (s) |
| --- | --- | ---: |
| Control cut active | h1 | 239.99 |
| Control cut active | h2 | 201.64 |
| Revocation 941 read back | c1 | 297.593876084 |
| Last reply from the guest on the held stream | c1 | 304.71 |
| Last reply from the guest on the held stream | h1 | 255.74 |
| Both held requests timed out | h1 | 256.29 |
| Last mesh deadline at revision 888 | h1 | 258.417885731 |
| First sampled empty admission and flow sets after expiry | h1 | 258.56 |
| Mesh report first showed expired | h1 | 258.94 |
| Last mesh deadline at revision 918 | h2 | 217.899259170 |
| Control link restored | h1 | 274.01 |
| Mesh report open at revision 1006 | h1 | 274.64 |
| Acknowledgement of 941 read back | c1 | 323.729835143 |
| Control link restored | h2 | 235.65 |
| First retained reply after the gap | c1 | 333.39 |
| First retained reply after the gap | h1 | 284.41 |

The 34 s cuts dropped 227 control packets on h1 and 191 on h2. Both
clients received guest replies for more than seven seconds after c1
recorded the revocation. On h1 the last successful new connection
returned at 241.89 s. The next one was refused at 242.04 s. The first
request after the last reply on the established guest stream went out
at 255.79 s. Its timeout ended 2.13 s before h1's mesh deadline. The
observations show that traffic stopped early. They do not identify
which restriction first interrupted the stream.

The guest received 655 requests on 18 connections. Each
request matched a unique client tag. Its final request arrived at guest
boot time 18.293874008 s. All 532 independent reads reached the same
boot, through 82.000685122 s, with no later connection or request.

| Client | Attempts | VM replies | Retained replies | No reply | Retained replies after reopening |
| --- | ---: | ---: | ---: | ---: | ---: |
| h1 | 3,705 | 326 | 1,979 | 1,400 | 1,638 |
| c1 | 3,633 | 329 | 1,935 | 1,369 | 1,620 |

Neither client received a reply from expiry through the acknowledgement.
Even on c1's own clock, the first successful post-cut request began more
than 9.66 s after the acknowledgement read. Only h1's backend returned.
The kernel observations showed both tuples before expiry and only h1's
after reopening. Of 519 samples, one could not read the namespace at
284.09 s during replacement. The adjacent tables at 283.94 and 284.26 s
had three default-drop chains and no backend sets. The next sample, at
284.41 s, had only h1's address. The listener closed on withdrawal and
both temporary cut tables were gone. Both VM test processes and the
voter test exited successfully.

The client and filter samples use 10 ms uptime readings. The observed
UTC minus uptime range on each worker was 10 ms. This gives no bound
on inter-machine skew. The comparisons with the lease and acknowledgement
use the corresponding machine's own clock. Sampling cannot pinpoint the
last forwarded packet. The [separate stale-snapshot trial](#ingress-into-a-protected-kvm-guest-on-20-december-2026)
checked reordering. This run exercised a real Service Route over the mesh,
with a fixture connection from its backend to the VM. It did not expose a
VM directly as a Route backend, test the opaque relay or call an operator
revocation API.

```text
80cec5adce209c20788e8771c7af6983bff7d46860df3973ff6f8a423246f415  phase1.json
a4abf39e6e3fb5206b997029bf74eededc458dde1b3a1339ae55b76c17170f08  private-log-checksums
```

## A returning voter with a held execution on 20 December 2026

Four Ubuntu 24.04 ARM64 guests on one Mac ran the phase 1 build from
`923374e74`. Two were voters and two were KVM hosts. The build manifest
SHA-256 was
`80cec5adce209c20788e8771c7af6983bff7d46860df3973ff6f8a423246f415`.
The store test binary from `6c6eb8727` had SHA-256
`6762a8878d177ef8fb5c18ee5e1c00ee638174ebc670f11a3949f982a6d32813`.
Times below are UTC. Boot times in seconds are local to the specified guest.

### Two approved copies

In each trial the lab powered off c2 and stopped c1's daemon before
copying the store. A short-lived CLI approval named the frozen cut.
The [offline rehearsal](../../docs/testing.md#recovery-by-approval)
ran without the network as uid 65534 on a fresh private copy on c1.
The original store and identity hashes matched before and after each
run. The deployed installation never opened a published copy.

| Trial | c2 power-off request | Result on the copy |
| --- | --- | --- |
| `return-lost`, before placement | 22:57:02.108 | The lost node joined in quarantine, survived restart and passed cleanup and drain. |
| `held-return`, c2 leading term 2 | 23:15:11.545 | The same sequence completed with a protected execution. Both isolated starts carried the old grant. |

Both sources had zero unapplied entries. Each winner refused the old vote
and append, early learner admission and four incorrect cleanup reports.
The store refused four old-incarnation inventory and placement commands
and accepted four matching controls at the new incarnation. The return
restored no control role, CA or vote. Peer identity, the empty cleanup
report and the timing profile were test inputs. Replication used an
in-memory network.

Two earlier attempts on the first image exposed assumptions in the
rehearsal. Its operator command needed a synthetic session absent from
the deployment. The existing voter receipt queue also had a prefix.
The passing driver uses node-issued commands on deployed data and checks
that expected receipts append without changing that prefix. The synthetic
test still covers the operator command.

During the second run, from 23:15:11 to 23:15:22 including the fault,
the driver found one execution, one permit and one valid, restorable
confirmation. All five comparisons through the returned node's restart
matched the source. There was no new execution or new-epoch confirmation.
The two private output files had SHA-256
`ef1f3bf1ecc1d2bcf8740095f415cd5cdf8c73fd875853e4f5ebf6341225074d`
and `f76d5433b438a0ceb8f4b8f35c990c5ea412add78ed6e530baa0b0f716fb50c9`
in trial order.

### The original installation after the second cut

The supervisor on h1 recorded a stop at boot time 1315.832545248 with
a last deadline of 1316.010074985. Restarting the original voters gave
c1 term 3. The renewal pin stayed at index 62. The supervisor records
on h1 and h2 named different executions. Six status reads showed the
replica Ready at generation 1.

| Host | Samples with a QEMU process in a VM scope | Adjacent sample without that process |
| --- | --- | --- |
| h1 | 415 from 23:14:59.445 to 23:16:42.947 | 23:16:43.199 |
| h2 | 199 from 23:17:09.950 to 23:17:59.451 | 23:17:09.698 |

There were 721 samples per host, with at most 270 ms from the start
of one read to the end of the next. Neither series showed a second
VM or an overlap. The samples leave gaps and the guest clocks were
not calibrated against each other. These observations cover a restart
in the original epoch. Automatic rejoin and a duplicate-free return
after an approved live epoch change remain open.

## Return over an enrolled channel on 20 December 2026

At `77d8d6c20` the [two-worker rehearsal](cluster.md#race-two-recovery-claims-proof-8)
ran from 23:20:49 to 23:20:56 UTC. Guest b built the store test executable
with SHA-256 `6762a8878d177ef8fb5c18ee5e1c00ee638174ebc670f11a3949f982a6d32813`.
The two Ubuntu ARM64 guests on one Mac used new four-voter fixture stores
and certificates. Guest a had the higher candidate ID, b the lower.
Each time is a guest's reading. Boot times are comparable within one guest.

| Event | Guest | UTC | Boot seconds |
| --- | --- | --- | ---: |
| Pledged locally | b | 23:20:51.203 | 88.91 |
| Pledged locally | a | 23:20:51.312 | 154.43 |
| Claim went unanswered, no receipt collected | b | 23:20:51.427 | 89.13 |
| Conversion durable, reply withheld | a | 23:20:51.433 | 154.56 |
| Worker killed on that marker | a | 23:20:51.435 | — |
| Old-epoch open refused | b | 23:20:51.701 | 89.41 |
| Old-epoch open refused | a | 23:20:51.708 | 154.83 |
| Replayed identical receipts | a | 23:20:51.738 | 154.86 |
| Publication refused | a | 23:20:51.747 | 154.87 |
| Sole-voter publication verified | b | 23:20:52.519 | 90.23 |
| Joined in quarantine | a | 23:20:53.564 | 156.69 |
| Quarantine survived restart | b | 23:20:54.336 | 92.04 |
| Promotion survived restart | b | 23:20:55.500 | 93.21 |
| Earlier incarnation refused on the channel | a | 23:20:55.520 | 158.64 |
| Report from new incarnation applied | b | 23:20:55.537 | 93.24 |
| Original store unchanged and surrendered | a | 23:20:55.550 | 158.67 |
| Return verified | b | 23:20:56.278 | 93.98 |

The winner pinned the returning peer's key from the committed node row.
The old epoch, an unenrolled key and an early attempt to use the next
incarnation failed on the channel. The winner rejected the wrong sender,
a stale watermark and a wrong enrolment key before accepting the exact
empty report. Its direct store checks also refused old-epoch Raft traffic
and commands to the earlier incarnation. The return granted no control
role or vote.

The claim, replay and return crossed real mutual TLS connections. The
runner transferred the selected database separately. The source roster,
approvals, cleanup report, clock and drain bounds were fixtures. Raft
used an in-memory network. The workers ran no deployed daemon or workload.

## A planned outage with the installed supervisor on 20 December 2026

Three Ubuntu 24.04 ARM64 guests on one Mac ran the
[planned outage procedure](cluster.md#rehearse-a-planned-control-outage-proof-10)
with one stateless Linux VM under nested KVM. The installed build was
`923374e74`. The test executable from `1b25a806a` had SHA-256
`d0d91854f90a7cf3f5af8bd513e4340e5365aff93f2651c6d26ba857989c4c04`.
It ran in the supervisor unit on h1 and temporarily in the core unit
on c1. The original core executable placed the workload and took over
again after the outage. The trial checked the original unit command,
including its config, state and runtime paths. The test read those paths
from the system defaults and used the installed configuration.

An earlier installation exposed three setup errors. The debug test
exhausted its stack on c1. The placement tool correctly refused to
use the test executable as the installed voter. On h1 the test worker
tried to launch the test harness as a QEMU watchdog and the VM failed
to start. No outage was credited. The successful run used a fresh
installation, a 16 MiB test thread stack on c1, ordinary placement
before replacing the voter and the installed watchdog on h1.

### One execution across the stop

The supervisor on h1 recorded one execution on one boot. Its
last ordinary deadline before maintenance was 618.203736614 s since
host boot. The test companion sent the maintenance exchange over a
separate mutual TLS connection. The voter authenticated h1, matched
the only running execution and found no placement in flight. It
committed the offer at index 579 and the activation at 582. The
confirmation satisfied the store's solicitation. The gate refused
missing timing and 400 s of downtime. It cleared 120 s with a margin
of 50.541122305 s under the test timing.

| Observation | Guest | Time since boot (s) |
| --- | --- | ---: |
| Host sent the request for 200 s | h1 | 530.100569784 |
| Clearance | c1 | 566.076349541 |
| Serving returned after SIGTERM | c1 | 566.125637455 |
| Unit inactive and process gone, upper bound | c1 | 566.14 |
| Original QEMU process still present with voter down | h1 | 630.25 |
| Original executable listening again, upper bound | c1 | 670.26 |
| First ordinary grant decision after restart | c1 | 671.996368610 |
| Decision matching the first new deadline applied by h1 | c1 | 676.048422828 |
| Installed maintenance due time | h1 | 729.1 |
| Deadline on the first ordinary extension after restart | h1 | 730.201331068 |
| Maintenance completion bound | h1 | 737.6005 |
| Final sample of the same QEMU process | h1 | 834.81 |

The unit exit and listener bounds include one 10 ms tick for the
resolution of the guest's uptime reading. The upper bound from clearance
to confirmed process exit was 63.651 ms. The operator left c1 down for
104 s. The listener was back 104.135 s after serving ended. Control
was inactive on either side
of the separate h1 observation at 630.25 s. The restored voter reported
term 3. It granted 72 ordinary requests in the post-restart capture.
The first two carried deadlines shorter than the extension. The
supervisor logged 70 later deadlines, the first at 23:34:26.858 UTC.

From 23:32:11 to 23:37:41 UTC each host recorded 1,651 samples. The
largest gap from the start of one read to the end of the next was
220 ms. Every h1 sample had one VM scope with the same execution
generation, QEMU PID and process start time. Every h2 sample had none.
The supervisor logged no stop and the final control read showed one
Ready replica with zero exits and restarts. The joined clearance and
stop markers had SHA-256
`add84ee7ee607463277f53b3510ad7fd852e6a62ee997e515d21a876a7a7bfd2`.

This measures a single installed pair with a test controller, companion
and worker. The assumed bounds were one second of lost time on the host,
a host clock up to 10% fast, a controller clock up to 10% slow and a
ten-second stop tail. The run did not qualify those bounds or exercise
a shipping shutdown command. The observations cover VM continuity,
with gaps between samples. There was no in-guest progress counter.

## Voter crash before acknowledgement on 21 December 2026

**The original workload stopped on its ordinary lease. The first
replacement became Ready after the voter restarted.** Together with the
[planned stop](#a-planned-outage-with-the-installed-supervisor-on-20-december-2026)
and the [unplanned outage](#ordinary-expiry-with-one-voter-on-20-december-2026),
this covers the three outcomes of item 10 in the Linux VM lab.

We followed the [crash procedure](cluster.md#crash-the-voter-before-acknowledgement)
on fresh Ubuntu 24.04 ARM64 guests on one Mac. The sole voter c1 served
two hosts. Only h1 had a placement budget. A single stateless Linux VM ran under
nested KVM. The installed software came from `923374e74`. The unoptimised
test executable from `f35b95238` had SHA-256
`f33467ba436aec3b4dd6c7b79cdd77ff69fec1c03be251ad9d5a418a86756b45`.
It used the same installed watchdog and test-only maintenance path as
the planned stop. The supervisor passed its acknowledgement to the
companion, which withheld it from c1. Preparation alone conferred no
new lease.

### A worker that survived the voter

An earlier run on 20 December failed the return check. After a SIGKILL
the core unit lost its runtime directory. The old mesh worker still
listened in its namespace, but the socket at `/run/canaveral-core/mesh.sock`
was gone. Both hosts reported no verified direct path to c1. The voter
granted the same initial authority 23 times for the next execution.
It never started. Restarting just the mesh worker restored both paths.
A later execution started with under two seconds of authority left and
stopped. The fourth permit reached Ready. We discarded those guests.

The deploy script from `9218a52be` installed the new worker unit on
fresh guests. The installed binaries stayed at `923374e74`. The fresh
run observed its PID become zero and its socket disappear while c1 was
down. Starting only the installed core service brought up a different
worker, restored the socket and re-established both paths. No manual
worker restart was needed.

### The ordinary deadline still controlled the stop

The supervisor on h1 prepared a 200 s offer at 00:06:30.125 UTC.
After a three-second quiet interval, c1 found the offer at index 1096,
no activation, the same single admitted execution and no placement in
flight. The companion confirmed the same marker and exited successfully.
Only then did the operator send SIGKILL to the test voter. Systemd
reported `Result=signal`, `ExecMainStatus=9` and `MainPID=0`. We
verified that the process was gone. There was no shutdown clearance
or clean-stop marker. We did not collect a libtest summary from that
process. Its termination by signal was the required outcome.

| Observation | Guest | Time since boot (s) |
| --- | --- | ---: |
| Maintenance request sent | h1 | 395.620488024 |
| Preparation complete | h1 | 395.702014384 |
| No activation observed | c1 | 434.516071805 |
| Voter process gone | c1 | 434.87 |
| Last ordinary grant deadline | h1 | 487.329101480 |
| Calculated watchdog deadline | h1 | 487.075 |
| Supervisor confirmed the stop | h1 | 487.195046834 |
| First sample after the stop with an empty scope list | h1 | 487.22 |
| Installed voter listening again | c1 | 539.36 |
| First replacement grant decision | c1 | 555.438940521 |
| First sample of the new QEMU process | h1 | 523.81 |
| Deadline had maintenance activated | h1 | 594.6 |

Each clock is local to its guest. Uptime samples have 10 ms resolution.
The operator held the voter down for 104 s. The interval from observing
the old process gone to finding the listener was 104.49 s. On h1 ordinary
renewals continued until the crash. The calculated watchdog deadline
subtracts 250 ms from the last ordinary deadline and rounds down to
25 ms. The hypothetical maintenance deadline instead adds 200 s to
the request time, subtracts the one-second test allowance and rounds
down to 25 ms. The supervisor confirmed an unrequested halt 120.046834 ms
after that calculated time. We did not observe the watchdog timer
directly. Both hosts were empty before the installed voter started.

The single execution stopped 107.405 s before the hypothetical
extension. The lack of activation, the supervisor's last ordinary
deadline and the observed halt show that the offer never extended that
lease. The installed voter returned in term 3. We did not inspect the
old offer after restart. The next execution launched
at 00:08:38.243184 UTC. Control recorded 64 successful renewals for
that execution. The supervisor recorded 65 distinct ordinary deadlines
including the initial one. The final control read showed one Ready
replica with zero exits and restarts.

From 00:06 to 00:11 UTC each host recorded 1,651 scope samples. On h1
the final sample of the original VM was at 487.02 s, and the replacement
was present through 698.02 s. On h2 every sample was empty. There were
no observed overlaps or races. The largest sample gaps were 220 ms on
h1 and 210 ms on h2. These observations cover process presence with
gaps. They do not measure progress inside the VM. The pre-acknowledgement
marker had SHA-256
`c3f0c4ca90d6a42d8429d077033309b90e84bccae627d445322d42b8110d640f`.
The maintenance path still uses a test companion and assumed timing.
The run grants no production shutdown authority.

## Direct ingress to a protected VM on 21 December 2026

**The Linux lab passed the ingress case of item 9.** The ingress
host missed a committed revocation. On the compared host clocks the
last VM reply preceded the ingress deadline. The guest received no
further requests. When forwarding resumed, only the retained backend
answered. A comparison without a revocation saw the VM answer again.

Three Ubuntu 24.04 ARM64 guests on one Mac ran the
[direct attachment trial](cluster.md#phase-1-proof-9-ingress-expiry-and-catch-up).
They used the supervised binaries built from `923374e74`. The guest
image came from `0cdba9c51`. Both runs used the same VM image and
supervised binaries. The installation had one voter
on c1, ingress and the retained responder on h1, and the protected VM
on h2. We published a TCP Route to the Service on h1's port 9000,
reachable only by c1 and h1.

The stateless nested KVM guest owned the Service replica's address
`10.128.0.2`, its MAC and ports 8080 and 8090. The task namespace
bridged the project veth to the TAP. No host process forwarded bytes
to the VM. The guest accepted data only from the ingress attachment
at `10.128.0.67`. Its health check and the independent counter reader
used separate ports. The other backend was `10.128.0.66`. Both
replicas reported Ready and the listener reported serving before
the interruption.

### Comparison without a revocation

The first run used clients from `0cdba9c51`. The runner required the
listener to report serving again during the interruption. Control
already reported pending during the cut. The runner exited with an
error, and we verified that there was no request, commit or
acknowledgement file. The voter test on c1 exited with status 101 when
we stopped it before a revocation. This run is a reachability check
only. The later run used different clients.

The two 34 s cuts still showed what happened without it. Both clients'
persistent connections initially went to the retained backend. New
connections reached the VM. The VM supplied 35 replies before expiry
and 167 after reconnection. We repeated the trial with fresh guests
and required a persistent stream to each backend on each client before
interrupting control. The runner checked the original claim generation
during the cut.

### Revocation while both hosts missed control

The clients in this run came from `b4e21695d`. We interrupted only
TCP traffic to and from c1's port 18443 on each host. The ingress daemon
kept running. We did not test a daemon stall. The cuts dropped 250
packets on h1 and 196 on h2. The
test voter committed the revocation of h2's mesh key through the store,
checked that h1 still owed an acknowledgement, and recorded receipt
of that acknowledgement against the same revision. Neither host saw
revision 776 during its interruption. Both held VM streams still
returned replies for over five seconds after the commit.

| Event | Machine | Time since boot (s) |
| --- | --- | ---: |
| Ingress control cut active | h1 | 197.07 |
| Last reply on a new connection before the gap | h1 | 198.74 |
| Next new connection refused | h1 | 198.89 |
| First empty admission set observed | h1 | 199.57 |
| Backend control cut active | h2 | 164.32 |
| Revocation 776 read back | c1 | 244.912527690 |
| Last reply from the VM on the held stream | c1 | 250.67 |
| Last reply from the VM on the held stream | h1 | 211.03 |
| Next request on that stream timed out | h1 | 211.58 |
| Mesh deadline at revision 716 | h1 | 213.544641515 |
| First expired mesh report observed | h1 | 213.55 |
| First empty flow set observed after expiry | h1 | 213.65 |
| Mesh deadline at revision 769 | h2 | 183.784835575 |
| Ingress control link restored | h1 | 231.08 |
| Open mesh grant at revision 843 observed | h1 | 231.86 |
| Acknowledgement of 776 read back | c1 | 271.595532821 |
| Backend control link restored | h2 | 198.34 |
| Only the retained address in the reopened packet gate | h1 | 238.35 |
| First retained reply after the gap | h1 | 238.39 |
| First retained reply after the gap | c1 | 278.03 |

The ingress clock is the relevant clock for expiry. The next request on the held
stream to the VM timed out about 1.96 s before the mesh deadline.
The live samples do not isolate which restriction stopped traffic first.
The recorded uptime resolution was 10 ms. Paired UTC and boot readings
on each host varied in offset by at most 10 ms. The two mesh deadlines
were about 10.1 s apart on the paired UTC readings, with the backend
expiring later. The first
successful post-gap request on c1 started at 278.02 s, over 6.42 s
after c1 read back the acknowledgement on that same clock.

| Client | Attempts | VM replies | Retained replies | No reply | Retained replies after reopening |
| --- | ---: | ---: | ---: | ---: | ---: |
| h1 | 3,714 | 395 | 1,985 | 1,334 | 1,605 |
| c1 | 3,643 | 374 | 1,968 | 1,301 | 1,579 |

The VM processed 769 tagged requests on 44 connections. Its final
request was at 31.327320181 s on the nested guest clock. All 532
independent counter reads reached the same boot. The final 336 saw
no change to either count through 81.834170663 s. The independent
reader on h2 first saw the final counts at 00:30:55.316 UTC. The
ingress deadline maps to about 00:30:57.74 UTC on h1. This compares
observations on the outer hosts without equating the nested guest clock
to either host clock. The reader finished about 11.2 s before the clients.
The clients saw only
retained replies in that final interval. All 525 packet
gate reads succeeded. Each showed three default-drop chains. Both
backend tuples appeared together before expiry. No later read after
expiry showed the revoked tuple. Both control cuts were gone and the
listener closed on withdrawal. The two VM test processes passed.
We stopped the c1 voter only after its acknowledgement read-back.
Its test summary reported one pass and systemd reported exit 0.

The [message-level fixture](../../docs/testing.md#ingress-revocation-catch-up-evidence)
separately checks the precise lease boundary and a stale snapshot
arriving after a fresh mesh grant. The cut did not force that order.
The VM attachment, supervisor grant and administrative revocation
were test inputs. The Route still names a Service. This trial covers
Linux ingress only. It does not establish a public VM Route API,
operator revocation command or a working relay.

## A crash after the recovery receipt was confirmed on 21 December 2026

The [two-guest trial](cluster.md#race-two-recovery-claims-proof-8)
ran from 00:51:52 to 00:52:00 UTC. Guests a and b ran Ubuntu 24.04 on
ARM64 on one Mac. The store test executable built on b from `6deeec98d`
had SHA-256
`5ad92938baa459ff3c84b5d073210099ab6e9bf7cafea74877937eae20fab121`.
The runner and peer exchange sources matched `d28fe7268`. Guest a held
the higher candidate ID, b the lower one. Boot readings are in seconds
on the named guest. The process observer recorded only UTC for each kill.

| Event | Guest | Boot | UTC |
| --- | --- | ---: | --- |
| Durable self-pledge | b | 157.10 | 00:51:54.310 |
| Durable self-pledge | a | 207.77 | 00:51:54.485 |
| Claim unanswered, receipt missing | b | 157.32 | 00:51:54.532 |
| Durable conversion, reply withheld | a | 207.83 | 00:51:54.539 |
| First worker killed | a | | 00:51:54.541 |
| Two identical replies on fresh connections | a | 208.37 | 00:51:55.087 |
| Recorded receipt confirmed on the channel | b | 157.88 | 00:51:55.093 |
| Issuer confirmed its own receipt | a | 208.39 | 00:51:55.101 |
| Publication refused | a | 208.40 | 00:51:55.113 |
| Second worker killed | a | | 00:51:55.115 |
| Winner started from its publication | b | 158.67 | 00:51:55.880 |
| Normal replicated open refused on a fresh process | a | 209.29 | 00:51:56.002 |
| Collection and publication still refused | a | 209.30 | 00:51:56.015 |
| Sole voter restarted | b | 159.55 | 00:51:56.760 |
| Quarantine survived restart | b | 161.36 | 00:51:58.573 |
| Earlier incarnation refused on a new channel | a | 212.93 | 00:51:59.645 |
| Return verified | b | 163.27 | 00:52:00.484 |

The second kill required the receipt that b read back from disk to
match the one a had issued. The protocol establishes that ordering
without comparing guest clocks. Both kills targeted the higher worker
and ended it with SIGKILL. A fresh worker had to get
`RecoverySurrendered` when it opened the original store, with the
records unchanged. The runner exited successfully. Neither guest
retained a test directory or a listener on the trial port.

These are store test processes with a four-voter fixture, fresh TLS
credentials and a test clock. The trial shows exclusion at store open
after acknowledgement. It did not attempt an election between deployed
daemons, reboot a guest or run a workload.

## Return from a second boot on 21 December 2026

The returning controller confirmed its new incarnation after a real
power-off and a **second** boot. Its first boot failed before it
connected. The failure and the correction belong to the same trial.
The recovered store remained private and never dispatched a replacement.

Two control-only guests and two Linux hosts ran on one Apple silicon
Mac. Each host ran one stateless VM under nested KVM. The installed
binaries came from `923374e74`. The two-host stop measurements and 20
clock receipts yielded measured lab profile 1. Both voters applied it,
both executions renewed after each voter restart, and neither voter
reported a loss pin. Both VMs were Ready with no restarts.

| Test executable | Source | SHA-256 |
| --- | --- | --- |
| Private store on c1 | `1fa0b7d46` | `87592d36b808b937cab7c3742eb814893e0f336e166e4aea78c6f4dc48afc332` |
| c1 companion and first c2 boot | `93d1b05a3` | `0b79e4a00a13bfd142f0e010997a389d4aa3d489d054ce7df739741ea9adbe7c` |
| Second c2 boot | `87a6d5b75` | `79d5300f976daa9cb5746e7f1ed31ddd0467ff571c90e12fb3a36a9d4b2ede49` |

The guest columns use seconds since that guest booted. The fault
observer recorded UTC for the power-off. Journal timestamps are
observations of the test messages. UTC is rounded to milliseconds.

| Event | Guest | Boot | UTC |
| --- | --- | ---: | --- |
| Last marker on the original boot | c2 | 1092.08 | 01:24:52.149 |
| Guest off | observer | | 01:24:56.841 |
| Peer marker after power-off | c1 | 1134.68 | 01:24:56.914 |
| Installed voter stopped cleanly | c1 | 1135.14 | 01:24:57.372 |
| CLI approval accepted on the copy | c1 | 1172.439 | 01:25:34.668 |
| Last observed original QEMU on h2 | h2 | 1089.33 | 01:26:03.883 |
| First empty scope inventory on h2 | h2 | 1089.53 | 01:26:04.079 |
| Last observed original QEMU on h1 | h1 | 1128.60 | 01:26:05.474 |
| First empty scope inventory on h1 | h1 | 1128.80 | 01:26:05.674 |
| Recovered store waiting for the returning voter | c1 | 1298.410 | 01:27:40.639 |
| First boot rejected its local checkpoint | c2 | 6.103 | 01:27:56.513 |
| Corrected service started on a new boot | c2 | 4.638 | 01:31:33.063 |
| Enrolment proof accepted on the connection | c1 | 1531.811 | 01:31:34.040 |
| Promotion reported to the companion | c1 | 1595.638 | 01:32:37.867 |
| New incarnation confirmed | c2 | 69.493 | 01:32:37.918 |
| Store test passed | c1 | 1595.699 | 01:32:37.928 |

The first c2 service exited with status 101. Its saved admission
checkpoint named c1 as sole voter and c2 as a peer. It predated c2's
promotion from learner. The [corrected check](../../src/apps/daemon/src/node_enrolment/control/lab_return.rs)
uses that stable checkpoint to pin the one other voter. The store
separately requires c2 to be a voter in the approved cut and frozen
Raft roster. A capacity check held the next start until the build
guest stopped. The new c2 service then started automatically on boot.
It had no regular daemon, mesh or workload service running. A
boot-specific inspection found no remaining resources on that
control-only guest.

The private store waited 125.02 s on c1's boot clock before seeding.
Its same-user companion checked c2 on a TLS connection. Quarantine
survived a store restart. Four incorrect cleanup reports failed.
Boot samples at 1573.62 and 1593.86 bracketed the successful promotion
attempt, including its mesh drain. Four earlier-incarnation commands
failed and four corresponding current commands applied. Both
companions exited successfully and the store reported
`guest_return=verified`. The two executions, permits and carried
confirmations matched at five checkpoints and after shutdown. The
original c1 database and marker remained byte-identical.

Two overlapping sampling periods covered 01:24:43.673–01:34:44.003
on h1 and 01:24:43.677–01:34:44.006 on h2. Each host supplied 3,177
observations. The largest observed gap between starts was 210 ms.
Each had one original QEMU identity, followed by empty inventories
through the return. No observation caught two copies of a workload.
The samples cannot rule out events between reads.

The [return test](../../docs/testing.md#recovery-by-approval)
used an isolated Raft transport. The test companions reported a
trial watermark and issued no usable member credentials. The
returning node became Active with no control role or vote. Neither
original daemon ran the new epoch. All four guests were removed.

## Return on the first boot on 21 December 2026

On a fresh two-voter deployment the lost controller rejoined the
private recovered store on **its first boot**. Its boot service ran
once, with no restart or manual retry. Both original VM scopes
emptied before the return. The recovered store issued no new VM
execution.

This repeated the [previous trial](#return-from-a-second-boot-on-21-december-2026)
with fresh data. Both controllers used the corrected companion from
the start. The installed binaries came from `923374e74`. There was
no rebuild during this trial.

| Test executable | Source | SHA-256 |
| --- | --- | --- |
| Private store on c1 | `1fa0b7d46` | `87592d36b808b937cab7c3742eb814893e0f336e166e4aea78c6f4dc48afc332` |
| Companion on c1 and c2 | `87a6d5b75` | `79d5300f976daa9cb5746e7f1ed31ddd0467ff571c90e12fb3a36a9d4b2ede49` |

Four Linux guests shared one Apple silicon Mac. Both hosts ran nested
KVM. The 20 clock receipts and two stop trials per host supplied lab
profile 1. Both executions renewed after each voter restart. Neither
voter had a loss pin, and each host had one Ready VM with no restarts.

Each boot column is in seconds on the named guest. The two c2 boots
have different origins. The observer recorded power-off and the
journals recorded arrival of the test messages. UTC is rounded to
milliseconds.

| Event | Guest | Boot | UTC |
| --- | --- | ---: | --- |
| Last marker on the original boot | c2 | 1019.44 | 01:55:03.971 |
| Guest off | observer | | 01:55:08.730 |
| Witness after power-off | c1 | 1057.37 | 01:55:08.798 |
| Original service stopped cleanly | c1 | 1057.82 | 01:55:09.245 |
| CLI approval accepted on the copy | c1 | 1072.414 | 01:55:23.835 |
| Last observed original QEMU on h1 | h1 | 1069.84 | 01:56:35.750 |
| Last observed original QEMU on h2 | h2 | 1037.50 | 01:56:35.753 |
| First empty inventory on h1 | h1 | 1070.05 | 01:56:35.953 |
| First empty inventory on h2 | h2 | 1037.71 | 01:56:35.954 |
| Recovered store waiting for the returning voter | c1 | 1198.437 | 01:57:29.858 |
| Boot service started | c2 | 4.839 | 01:57:39.262 |
| Empty controller inspection passed | c2 | 6.014 | 01:57:40.438 |
| Enrolment proof accepted on the connection | c1 | 1209.526 | 01:57:40.947 |
| Promotion observed | c1 | 1273.290 | 01:58:44.712 |
| New incarnation confirmed | c2 | 70.316 | 01:58:44.740 |
| Store test passed | c1 | 1273.346 | 01:58:44.767 |

The [one-shot service](cluster.md#return-a-control-only-voter-on-its-first-boot)
ran with c2's original daemon and mesh inactive. Both were disabled
for that boot. The installed enrolment and a fresh mesh key were
proved on a connection to the surviving controller. The returning
node entered quarantine, and the recovered store restarted. Four
incorrect cleanup reports were refused. Promotion required the
matching report and the drain on c1's boot clock. Four commands to
the earlier incarnation failed and all four controls on the new
incarnation applied across a further restart. The two old-epoch Raft
requests were refused.

Both companions and the store test exited successfully. The store
reported `guest_return=verified`. All five checkpoints and the final
read found the same two protected executions, permits and
confirmations. The original c1 database and marker remained
byte-identical.

Each host supplied 1,901 scope observations, from
01:54:58.349 to 02:01:18.359 on h1 and 01:54:58.352 to 02:01:18.356
on h2. The largest observed interval between sample starts was
210 ms. Each host had 488 samples of its own original QEMU
process, then only empty inventories. No sample raced a process
change. The observations exclude a second execution at those
samples only.

The check used the measured lab profile and a boot clock. The
private store ran Raft in memory and trusted a same-user companion
for the peer evidence. The cleanup watermark came from the trial.
The returning node became Active with no control role or vote.
Neither installed daemon entered the new epoch. No workload
restarted under recovered authority. All four disposable guests
were removed.

## Two surviving voters with an unapplied entry on 21 December 2026

The first attempt on four deployed voters **stopped before approval**.
Both surviving stores had an unapplied entry. This attempt gives no
evidence of a winner or a return.

Four Linux control guests and two Linux workload hosts shared one
Apple silicon Mac. The installed binaries came from `923374e74`.
All four voters confirmed measured lab profile 1. Both nested KVM
VMs were Ready with no restarts after the voters restarted. The
leader reported after applying the profile was c2 in term 5.

The observer recorded c3 off at 02:25:55.762 UTC and c4 off at
02:26:00.028. The remaining voter services stopped cleanly on c2
at 02:26:00.569 (1153.60 s since boot) and c1 at 02:26:00.918
(1186.13 s). The private store test from `bc4126a8a` found two
renewal confirmations, no loss pin and one unapplied entry on
each copy. A read-only check on each copy found
`observe_protected_host_silence` at log position 622, after a
renewal confirmation at 621.

The [held execution check](../../docs/testing.md#recovery-by-approval)
requires the selected log to be fully applied. We stopped at
manifest derivation. We did not truncate the log, advance the
applied position, sign an approval or start either worker.
The first empty scope observations came at 02:27:28.880 on h1
(1136.45 s) and 02:27:28.878 on h2 (1104.45 s). Both original
database files and identity markers matched their cold copies.

## Competing survivors on a deployed four-voter cut on 21 December 2026

Only c1 published a recovered store. The c3 worker remained
surrendered after two process deaths, including one after receipt
confirmation. On c3's next boot a test service rejoined the private
store through quarantine and cleanup. This is Linux VM evidence for
[proof 8](../../docs/architecture.md#what-phase-1-must-prove).

The [earlier attempt](#two-surviving-voters-with-an-unapplied-entry-on-21-december-2026)
ended before approval. In each of the next three deployments, c1
had the highest node ID and was the only voter in the other
controllers' saved admission checkpoints. No pair met both the returner's
trust check and the candidate ordering rule. We discarded those
setups before timing, workload placement or fault injection.

In the fourth fresh deployment, c1 could pair with c2 or c3.
Four Linux controllers and two Linux workload hosts shared one
Apple silicon Mac. All ran the installation from `923374e74`.
Each host ran one stateless Linux VM under nested KVM. The lab
profile combined 32 clock receipts and four stop receipts. All
four voters reported version 1 with the same digest and no loss
pin. The leader after rollout was c1. Both eligible pairs
needed it. We restarted c1 while all four voters were available.
They agreed on c2 in term 5. Both workloads were Ready in the same
generations with no exit or restart.

The [offline selector](cluster.md#competing-workers-on-stopped-voter-copies)
from `ae7ac58bc` chose c1 and c3 as survivors. We powered off c4
and then the leader. We stopped the two remaining voter services
cleanly and kept them off. Each private copy had two renewal
confirmations, no loss pin and no unapplied entry. The CLI signed
two trial approvals for this cut, one naming each candidate.

| Test executable | Source | SHA-256 |
| --- | --- | --- |
| Store workers and private recovery | `bc4126a8a` | `46a44da50a71a07ad143f549bf566ac895d8d6aa395987856d8bc98709356793` |
| Companions on c1 and c3 | `dd239296a` | `b31ef8216066fa43aa84ba9924d0b39a41362a661f182b6712ac26c37df53110` |

### Two worker crashes

Each worker used its own voter's cold copy. Each first pledged to
itself and then sent its claim over mutual TLS with fresh trial
certificates. In the chosen pair c1 had the lower node ID.
c3 converted its pledge, withheld the reply and was killed.
c1 had no receipt from c3.
After restart c3 served the same receipt twice. c1 read it back
from its own store and sent it to c3 for confirmation. The runner
required the exact marker and a SIGKILL exit on both occasions.

Boot times are seconds on the named guest. UTC marks when each
process recorded its observation. For example, c3 logged conversion
after checking the durable state, 11 ms after c1 logged the missing
reply on its clock. The exchange and the local checks establish
the order of operations.

| Event | Clock | Boot | UTC |
| --- | --- | ---: | --- |
| Power-off scheduled | c4 | 1134.63 | 03:13:27.597 |
| First guest off | observer | | 03:13:32.228 |
| Witness after first power-off | c1 | 1242.50 | 03:13:32.292 |
| Power-off scheduled | c2 | 1206.38 | 03:13:32.799 |
| Leader off | observer | | 03:13:37.322 |
| Witness after leader power-off | c1 | 1247.59 | 03:13:37.382 |
| Original service stopped | c3 | 1178.19 | 03:13:37.888 |
| Original service stopped | c1 | 1248.39 | 03:13:38.180 |
| Pledged locally | c1 | 1275.97 | 03:14:05.759 |
| Pledged locally | c3 | 1206.12 | 03:14:05.818 |
| Started claim | c3 | 1206.13 | 03:14:05.823 |
| Started claim | c1 | 1276.18 | 03:14:05.969 |
| Refused c3's claim | c1 | 1276.20 | 03:14:05.987 |
| Claim unanswered, no peer receipt | c1 | 1276.20 | 03:14:05.989 |
| Conversion durable, reply withheld | c3 | 1206.31 | 03:14:06.000 |
| First worker death | c3 | 1206.31 | 03:14:06.002 |
| Old epoch refused on restart | c1 | 1276.65 | 03:14:06.442 |
| Old epoch refused on restart | c3 | 1206.81 | 03:14:06.508 |
| Served first replay | c3 | 1206.99 | 03:14:06.681 |
| Collected replay | c1 | 1276.90 | 03:14:06.691 |
| Served identical second replay | c3 | 1207.01 | 03:14:06.702 |
| Receipt confirmed | c1 | 1276.91 | 03:14:06.704 |
| Receipt confirmed | c3 | 1207.02 | 03:14:06.716 |
| Second worker death | c3 | 1207.27 | 03:14:06.968 |
| Reopened surrendered | c3 | 1207.49 | 03:14:07.182 |
| Both receipts durable | c1 | 1277.62 | 03:14:07.410 |
| Refused old authority and publication | c3 | 1207.75 | 03:14:07.441 |

Both workers exported their stores from cold processes. Neither
worker published. On c1 the store test independently replayed the
approvals on throwaway reference copies. It compared each export
with its reference as rows, except for the refusal audit table.
It required the consumed approvals, surrender records and receipts
to match. Only copies of the worker exports could then seed the
new epoch. c3 could neither collect a winning set nor publish.

### Return of the surrendered survivor

We stopped the c3 guest after exporting its store. On c1 the
store test sampled 1,283.20 s and 1,408.23 s on the same boot clock
around the seed wait, a 125.03 s interval. We powered c3 back on
once both host inventories were empty and the private store was
ready. The boot times below are local to each guest. The new c3
boot has a different origin.

| Event | Clock | Boot | UTC |
| --- | --- | ---: | --- |
| Approvals and both exports accepted | c1 | 1283.189 | 03:14:12.976 |
| Last original QEMU observed | h2 | 1161.54 | 03:15:03.447 |
| Last original QEMU observed | h1 | 1192.38 | 03:15:03.641 |
| First empty inventory | h2 | 1161.75 | 03:15:03.657 |
| First empty inventory | h1 | 1192.58 | 03:15:03.841 |
| Published store waiting for c3 | c1 | 1408.930 | 03:16:18.716 |
| Boot service started | c3 | 4.154 | 03:16:36.575 |
| Empty controller inspection passed | c3 | 5.161 | 03:16:37.583 |
| Returning node proved its enrolment | c1 | 1427.843 | 03:16:37.630 |
| Companion observed promotion | c1 | 1491.540 | 03:17:41.326 |
| New incarnation confirmed | c3 | 68.969 | 03:17:41.390 |
| Store test passed | c1 | 1491.604 | 03:17:41.390 |
| Boot service finished | c3 | 68.972 | 03:17:41.393 |

The [one-shot service](cluster.md#return-a-control-only-voter-on-its-first-boot)
on c3 ran `c2_return_trial`. The name identifies the second companion
role. The pair selector `c1,c3` assigned it to c3. The two lost voters,
c4 and c2, stayed off. The returning service completed on the first
boot with no restart. The store test and both companion tests passed with
exit 0. The private store reported `guest_return=verified`.

- c1 was the sole voter in epoch 2. On three starts during return,
  the old c3 copy remained surrendered. Its old-epoch vote and
  append were refused. The two lost voters' revocations stayed intact.
- c3 entered quarantine. It could not gain admission early, including
  after a restart. Four incorrect cleanup reports failed. After exact
  cleanup and the mesh drain, c3 became Active without a control role
  or a vote. Four commands for the earlier incarnation were refused
  and all four controls for the new incarnation applied.
- The selected store kept two execution records, two permits and two
  renewal confirmations through five return checks and shutdown.
  Both original databases and identity markers matched the cold
  copies. Both worker exports still matched their recorded digests.

The host scopes matched the two executions in the timing profile.
From 03:13:17 to 03:21:32 UTC each host recorded 2,476 samples.
The largest gap between sample starts was 210 ms. The same QEMU
process was visible in 533 samples on h1 and 532 on h2. Neither
host reported a read race or a second execution. Once empty, the
scopes stayed empty through the end of sampling. The observations
cannot rule out activity between samples.

The workers used trial credentials. The returning companion used its
installed enrolment on a separate connection. The private store trusted
a same-user companion for that evidence and ran Raft in memory. The
cleanup watermark came from the trial. Surrender and the epoch change
applied only to the copies. The installed daemons stayed in epoch 1.
No VM started under the recovered authority. All six disposable
guests were removed.

## Supervised Apple host on 21 December 2026

The physical Mac hosted a protected stateless Linux VM under
Virtualization.framework. On this one machine the supervisor renewed
the guest, enforced the deadline that was actually installed in each
maintenance case and moved the workload in both directions with a Linux
KVM supervisor. The [Linux VM proofs](../../docs/lab.md#rehearsal-map)
have their own records.

AMS Studio was an Apple M4 Max running macOS 27.2.1 (26B131). It stayed
awake. The workload had two vCPUs, 2 GiB of RAM, direct kernel boot,
no NIC and a vsock echo server. The helper had a verified Apple
Development signature and the virtualization entitlement. Two Lima
guests, c1 and c2, were running alongside the first four cases. Their
uptimes advanced from 596.59 to 1188.06 s and 565.95 to 1157.42 s
respectively across those cases. A third guest, h1, hosted nested KVM
for the moves. All three ran Ubuntu 24.04.5 LTS arm64 with kernel
`6.8.0-147-generic`. Their clocks, power and CPU capacity share one
physical failure domain.

The [timing record](apple-2026-12-21.json) preserves the observations
in nanoseconds, selected file hashes and the log positions. The direct
tests and elections used the same signed helper and Linux media. The
maintenance command built its own artifacts. The mixed moves used a
separate disk and initramfs. The receipt graders checked the original
identities and boot sessions before we omitted them from this record.
The reduced record can be used to check the arithmetic, but cannot
repeat the identity checks.

### Renewal and maintenance

At `2ec639274` the first attempt failed before guest launch. The
fixture allowed two seconds for a driver stop and the Apple driver
requires three. The driver also lacked a way to start paused with the
supervisor's reserved generation. At `b79c9a344` we used a new instance
for each run, armed the reserved generation before resume and allowed
3.2 s from deadline to observed stop, including 200 ms to initiate it.
The KVM allowance stayed at 2.2 s. The direct runs used the helper built
at `2ec639274`. Its source was unchanged.

The [maintenance command](../../docs/lab.md#maintenance-and-elections-on-an-awake-apple-host)
then repeated the three cases at `743c7854d` with its own build and
freshly signed helper. The Mac hosted the test voter and supervisor
in separate processes. The Linux guests did not vote in these cases.

The last echo and armed deadline below are seconds on the Mac's
continuous clock. The last two columns measure from that deadline
to the first observation of the matching framework proof and then to
the driver's stopped observation. The proof carries a generation and
helper PID but no timestamp. A stop shortly before the deadline could
fall between polls, which were scheduled 25 ms apart. The UTC ranges
cover the test process for the direct runs and the full case for the
command runs.

| Revision | Case | UTC | Last echo (s) | Deadline (s) | Proof seen (ms) | Stopped seen (ms) |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `b79c9a344` | Renewal | 09:34:17–09:36:02 | 35494.495 | 35506.452 | 23.815 | 26.793 |
| `b79c9a344` | Before acknowledgement | 09:36:19–09:38:04 | 35617.052 | 35629.003 | 28.352 | 31.535 |
| `b79c9a344` | Voter restart | 09:38:16–09:41:34 | 35817.718 | 35838.515 | 44.516 | 46.423 |
| `b79c9a344` | Extension | 09:41:46–09:44:00 | 35958.444 | 35984.396 | 40.722 | 42.011 |
| `743c7854d` | Before acknowledgement | 10:05:27–10:07:19 | 37371.264 | 37383.252 | 11.492 | 17.179 |
| `743c7854d` | Extension | 10:07:26–10:09:47 | 37505.870 | 37531.827 | 13.707 | 17.031 |
| `743c7854d` | Voter restart | 10:09:55–10:13:20 | 37723.947 | 37744.749 | 25.217 | 28.694 |

The ordinary renewal kept the same generation running beyond its first
deadline at 35494.448 s. Losing the relay before acknowledgement left
the ordinary deadline intact in both attempts. The proposed deadlines
were 36138.196 and 37892.446 s. With activation installed, both guests
answered after ordinary completion (35958.410 and 37505.846 s) and
stopped on the extension when no new grant arrived.

In the restart cases the test voter closed its listener and store. It
returned after 93.507 and 93.509 s respectively. The supervisor received
replies at 35748.505 and 37654.734 s while the voter was down, after
the ordinary completion bounds at 35748.490 and 37654.694 s. A fresh
request over mutual TLS obtained a higher-term renewal for the same
execution. Each guest answered again after the extension's completion
bound (35817.678 and 37723.907 s). Each run ended with one admission,
one confirmed halt and release of the permit.

The 110 s clearance used assumed clock limits, a test relay and a
test acceptor for maintenance messages. Ordinary renewal used the
restarted voter's actual listener. The test gate refused missing timing
and a 200 s outage. None of these trials qualifies a production shutdown.

### A cold move in each direction

The [mixed-owner procedure](cluster.md#move-between-an-apple-host-and-nested-kvm)
used Mac and Linux executables from `6af2fa187` and the same signed
helper as the direct runs. Four SQLite voters in one c1 process used
in-memory Raft links. The supervisors ran on the physical Mac and on h1.
The relays used the lab management connections. The controller refused
reassignment before the halt. After the move, replaying the source
report left the destination's admission intact.

The first Apple-to-KVM attempt timed out waiting for the KVM boot
marker. With the common kernel command line, writing to the default
console did not reach QEMU's serial log. We changed the guest initramfs
to write directly to the detected serial device and checked a standalone
boot. Fresh runs in both directions passed the identity, media, deadline
and log-position checks. The ordered media digest for both owners was
`a3df735979a48b8b57576266377353d1a3c870afeea624c2c7b2bfc5597e0495`.

We repeated both directions with the clock comparison from `bac811582`.
The source grant was at log index 63. We read back retirement at 67,
the new permit at 70, the destination grant at 76 and release at 80.
These are separate runs with fresh stores. Each guest booted and ran
past its first lease. The Apple guest answered an echo 32.232 ms after
that deadline as the source and 33.289 ms after it as the destination.
The timing record includes both `echo_ns` readings from the Apple test
logs. Neither supervisor received further grants after its renewal.

| Direction | Coordinator UTC | Latest source bound (Mac s) | Earliest destination request (Mac s) | Minimum separation (ms) |
| --- | --- | ---: | ---: | ---: |
| Apple to KVM | 10:13:38–10:17:13 | 37875.159283 | 37875.698055 | 538.772 |
| KVM to Apple | 10:17:23–10:20:58 | 38100.072671 | 38100.678276 | 605.606 |

We took the later of the source's native stopped observation and
supervisor confirmation and the destination's first lease request,
which precedes launch. Only the Linux side needed projection onto the
Mac's continuous clock. The three round trips on h1 took 0.512, 0.372
and 0.452 ms in the first run and 0.531, 0.548 and 0.506 ms in the
second. The bounds include the 10 ms Linux uptime resolution and the
lab's 2,000 ppm relative rate allowance. The table uses the stricter
grader at `ad0c84c5c` on the same receipts. We configured the outer
samples and the relay to use `mach_continuous_time`. The timing record
identifies that choice and the hashes of the sampler, capture script
and relay. The timestamps alone cannot identify the clock. The two
intervals remained separate after allowing for a constant offset up to
the full outer sampling delays. This measures a cooperative restart from
identical media. Replacement after a physical host failure remains untested
on the Mac.

### Two leader changes within one lease

The Apple election case at `e65e14ae2` ran from 10:21:10 to 10:23:05
UTC. The physical Mac ran the separate supervisor and the same guest
through both cuts. Four SQLite voters shared an in-memory Raft network
in the test controller on the Mac. The controller used the renewal
listener over mutual TLS. A private socket connected the supervisor
to the test relay. The voter numbers are local to the test. The Linux
guests ran alongside it.

| Mac continuous time (s) | Observation |
| ---: | --- |
| 38227.494 | One-way cut at voter 1, term 3. |
| 38239.331 | Control read the supervisor's renewal request with term floor 3. |
| 38249.395 | Voter 1 refused that request. Voter 0 led in term 4. |
| 38249.616 | Voter 0 renewed the same request. All four voters applied the grant at index 65. |
| 38249.650 | The test isolated voter 0 in both directions. |
| 38250.453 | Control read a fresh challenge with term floor 4. The supervisor had installed the renewal. |
| 38251.340 | Voter 0 refused. Voter 3 led in term 5. Control closed its reply stream without a further grant. |
| 38317.357 | The same guest answered an echo after the original deadline at 38317.300 s. |
| 38329.301 | The one renewal came due. |
| 38329.336 | The supervisor saw the framework proof. The driver observed Stopped at 38329.338 s. |
| 38329.454 | Control read the stop report. Voter 3 accepted it and the admission cleared on all four voters. |

These are observation times, including the time spent waiting for a
refusal. They do not measure election duration. Neither deposed voter
signed the request it refused. The supervisor retained the one renewed
deadline and every voter's last renewal position still matched that
grant after healing. No replacement ran during these cuts.

We added an independent host check that the renewal term exceeded
the floor in the supervisor's own request. The test at `f88001a17`
exited successfully, but the parent's last log message interrupted the
child's result line. We excluded that transcript. At `a9e6bc0b7`
Control sampled the same receipt event and deferred printing it until
the child exited. A new run from 10:30:57 to 10:32:51 UTC passed both
processes and the timing checks. Voter 1 refused in term 3, voter 0
renewed in term 4 and then refused the next request, and voter 2 took
the stop report in term 5. The echo at 38903.825 s followed the first
deadline at 38903.794 s. The renewed deadline was 38915.799 s. The
framework proof and stopped observation followed by 34.596 and
37.825 ms respectively.

### Scope of the Apple result

| Phase 1 item | What the awake Mac contributed |
| --- | --- |
| 1 and 2 | Native expiry and a timed cold move in each direction. The host was never powered off, partitioned, paused or killed. |
| 4 and 5 | The native supervisor kept one generation through two elections, one asymmetric split and two refusals. The cuts affected the test voters. |
| 6 | The voter roster was fixed and loss detection was inactive. The membership and early-loss checks belong to the Linux VM trial. |
| 7 and 8 | Recovery and rejoin used private stores in the Linux lab. The Apple guest did not enter a recovered epoch. |
| 9 | The Apple guest had no NIC. The Linux ingress result remains separate. |
| 10 | The Apple supervisor enforced ordinary, extended and renewed deadlines with a test controller. Restarting a replacement after a longer outage was shown on Linux. |

Physical sleep and wake were outside the approved session. The installed
Mac daemon did not admit a VM. These results leave production timing,
installed Mac containment and the independent-machine soak unverified.

## Jellyfin and storage on 21 December 2026

A real Jellyfin container resumed playback from the same configuration
filesystem after a planned change of storage node. It could also serve
and transcode a video with one secondary disconnected. A separate
quorum test kept a writer open across a partition and checked what it
could write after the other disk took over.

These were [single-machine trials](storage.md) on arm64 Linux guests.
All guests shared one Mac. The Canaveral runtime used the pinned
containerd and runc. A fixture supplied the execution and directories.
The host scripts drove the storage devices directly. No installed daemon
scheduled a stateful replacement. No test cut power to the Mac or
established a production timing bound.

The tables give UTC when the Mac received a reply. Guest values are
seconds since boot from the guest that produced the reply. Each runner
checked that a guest kept its boot and that its samples did not go
backwards. Do not subtract readings from different guests. The order
comes from waiting for the required observations before the next step.

### Workload and local configuration

A separate replica at `da9d88c63` used writable local configuration, a
bounded transcode cache and a read-only media mount. Its pinned arm64
manifest was `sha256:c9f6c6d162f8eedc7344a7c66fb4a2f1fe5c871322794ba477a38ca04add9405`.
The first attempts exposed an image health check, missing configuration
polling, insufficient cache space and system calls needed for network
notifications and file metadata. The working replica ran as UID 65534
with a read-only root. The extra system calls apply only to the isolated
directory fixture. The guest checked the HTTP health endpoint before
allowing a loopback connection.

The client compared an initial 8 MiB and a 128 KiB range halfway through
a movie against the mounted file. It decoded three frames from the
original and three from a lower-resolution software transcode starting
at 30%. It recorded that position and stopped the session. These are
checks of delivered bytes and frames. The client supplied the play
method in its progress report.

At 16:13:47.823 UTC the owner requested a stop. At 16:13:50.138 it had
the destruction marker and the old task and listener were gone. By
16:14:58.720 a new generation answered the health check. The same
server and item returned the saved position in user data and Continue
Watching. The client verified both ranges and decoded frames again.
The first scan and playback used a development copy of the probe.
The committed [probe](media-playback.mjs) also ran against generated
media in the storage trial below.

### Remote writes and loss of quorum

Both trials ran at `920971249` on kernel `6.8.0-147-generic`. The
storage link used WireGuard within the lab. In the first trial, A served
a 32 MiB file through NVMe/TCP. The kernel reported no reservations.
An initiator identifier restricted access and A synchronously disabled
the namespace before exporting the same file under another name.

| UTC | Guest and uptime | Observation |
| --- | --- | --- |
| 17:07:15.163 | B 5527.71 | Held the descriptor open after a successful direct write and flush |
| 17:07:15.519 | C 5498.19 | Early connection refused, matched to a denial at A |
| 17:07:15.757 | A 5557.63 | Withdrew the first export without a cooperative disconnect |
| 17:07:16.197 | B 5528.75 | Write on the original descriptor failed with `ENOSPC` |
| 17:07:17.120 | C 5499.79 | Wrote and flushed after verifying the original data |
| 17:07:17.699 | B 5530.25 | Write at another offset on the same descriptor failed with `ENOSPC` |
| 17:07:19.070 | A 5560.94 | Final read matched the expected bytes, including both untouched offsets |

The target and C saw neither stale write. B could not connect to either
export. All 34 checks passed and cleanup completed at 17:07:19.498.
An earlier attempt could not attribute a refusal to A while the old
controller was reconnecting. The passing run retained the descriptor
through both writes, then removed the stale controller and required
target-side evidence for a new connection attempt. This tests a
responsive target and distinct, trusted initiators. It establishes
neither reservation support nor fencing when the target itself is lost.

In the second trial A and B each held a 128 MiB backing file. DRBD 9.3.4
used protocol C, majority quorum and I/O errors on quorum loss. C cast
a third vote without a local copy. A retained a writable descriptor when
its storage link went down. Two guests reported a primary role during
the cut. Only B had quorum after its promotion.

| UTC | Guest and uptime | Observation |
| --- | --- | --- |
| 17:07:23.525 | A 5565.40 | Isolated after matching reads from both disks |
| 17:07:35.370 | A 5577.25 | First direct write failed with `EIO` after loss of quorum |
| 17:07:35.708 | B 5548.26 | Promoted normally with C present |
| 17:07:36.280 | B 5548.83 | Read the prior data, wrote and flushed replacement bytes |
| 17:07:36.515 | A 5578.39 | Second direct write on the old descriptor failed with `EIO` |
| 17:07:36.622 | A 5578.50 | Raw data still matched the first write |
| 17:07:36.726 | B 5549.28 | Raw data matched the replacement |
| 17:07:37.625 | A 5579.50 | Demoted after releasing the descriptor, before reconnecting |
| 17:07:40.684 | A 5582.56 | Replacement bytes still present after shutdown |
| 17:07:40.791 | B 5553.34 | Same bytes after shutdown |

Both final 4 KiB reads had SHA-256
`797df3b315128776d1df77d89852368794c37814db1f89a1978d6624601d16f0`.
The pre-heal reads rule out resynchronisation hiding a stale write in the
checked block. Cleanup completed at 17:07:41.204.

### Replicated configuration under Jellyfin

The first automated run at `046af31de` passed at 16:52:43.392 UTC.
The runner did not yet record its source revision or the installed
binary digest. The evidence matrix excludes that run.
A full repeat used `cb10a4974` for both the Mac runner and C's build.
It recorded the installed replica binary and playback script digests.
Each disk had 3 GiB of backing. The exported logical size was
3,221,090,304 bytes. C was both the compute guest and the diskless voter.
The media was generated on C. Only the server configuration, database
and viewing state were on the replicated filesystem.

| UTC | Guest and uptime | Observation |
| --- | --- | --- |
| 17:13:12.271 | A 5914.15 | Exported the current primary |
| 17:14:29.396 | C 5932.06 | First generation healthy on the newly formatted filesystem |
| 17:14:29.907 | B 5962.46 | Isolated the secondary |
| 17:14:43.406 | C 5946.07 | Verified original stream, saved progress, transcoded and flushed while B was isolated |
| 17:14:47.535 | C 5950.20 | Same task healthy after reconnection and resynchronisation |
| 17:14:48.958 | C 5951.63 | Stopped, destroyed, verified empty inventory and unmounted |
| 17:14:49.579 | C 5952.25 | Flushed and detached the controller |
| 17:14:49.762 | A 6011.64 | Withdrew the export and verified the device closed |
| 17:14:50.228 | A 6012.10 | Demoted |
| 17:14:50.753 | B 5983.31 | Promoted |
| 17:14:52.728 | C 5955.40 | Checked and remounted the same filesystem UUID from B without formatting |
| 17:15:59.642 | C 6022.31 | Second generation healthy with the original library |
| 17:16:00.133 | A 6082.01 | Isolated the new secondary |
| 17:16:13.640 | C 6036.31 | Verified the same server, item, 30% position, two ranges and software transcode during the cut |
| 17:16:22.911 | C 6045.58 | Same task healthy after A returned and replication caught up |
| 17:16:24.111 | C 6046.78 | Second execution destroyed and filesystem unmounted |
| 17:16:28.529 | A 6110.40 | Clean filesystem and digest after both devices went down |
| 17:16:30.775 | B 6083.33 | Same bytes and clean filesystem |

The cold checks read the full logical length and excluded the per-disk
DRBD metadata. Both copies had SHA-256
`dba63e628cb1a86033d8810dce3f1b727f3e0e5a83a215ecf7e51f745b2f87ea`.
All 17 checkpoints passed and all three guests confirmed cleanup by
17:16:31.885. The interruption between first shutdown and second
readiness included a fresh image pull. The test sampled service during
each secondary outage. It did not measure uninterrupted availability,
loss of the active export, loss of compute or automatic recovery.

### Repeat from three empty guests

At `d260cfb15` the operator recreated all three guests, built the driver
from the pinned sources, brought up a new private link and rebuilt C's
replica from the same commit. The NVMe/TCP run passed all 34 checks at
17:24:25.208 UTC. The DRBD partition run passed all seven checkpoints
at 17:24:47.159. Each confirmed cleanup before the next run.

The service trial ran from 17:24:47.222 to 17:28:17.838 UTC. The
installed replica and playback script matched the previous run. Their
respective SHA-256 digests were
`5b9d11ecf3e3caccb185673898428bc2ff02231b492dfcfdcff339ff7077fad6`
and `d2802347d7707c2e96d0b02b4947c32df880bd11629019fe6528937eae3e0335`.

| UTC | Guest and uptime | Observation |
| --- | --- | --- |
| 17:26:16.952 | B 377.81 | Lost contact as the secondary |
| 17:26:27.153 | C 457.70 | Streamed, transcoded and saved progress on A |
| 17:26:33.898 | C 464.44 | First execution destroyed and filesystem unmounted after resync |
| 17:26:34.652 | A 568.62 | Export withdrawn after C detached |
| 17:26:35.088 | A 569.06 | Demoted |
| 17:26:35.546 | B 396.40 | Promoted |
| 17:27:48.580 | C 539.12 | Second execution healthy on B |
| 17:27:49.066 | A 643.04 | Lost contact as the secondary |
| 17:28:02.579 | C 553.12 | Resume and transcode passed on B |
| 17:28:14.911 | A 668.88 | Clean filesystem after shutdown |
| 17:28:16.871 | B 497.73 | Same filesystem bytes after shutdown |

All 17 checkpoints passed and all three guests confirmed cleanup. Both
cold copies of this new filesystem had SHA-256
`5e0f7929a418ab1d2598124daeee1af9c84855619870f86474e4ca6215994e1f`.

### Repeat with the revised container owner

After the change to handle a lost Create reply, the service trial ran
again at `842658362` from 17:44:22.366 to 17:47:48.010 UTC. The
operator recreated both storage guests and rebuilt the replica on C.
This was a normal handover. Separate failure tests exercised the lost
reply. All 17 checkpoints passed and all three guests confirmed cleanup.

| UTC | Guest and uptime | Observation |
| --- | --- | --- |
| 17:45:51.591 | B 171.14 | Disconnected the secondary |
| 17:46:02.482 | C 1633.03 | Playback, software transcode and saved position verified on A |
| 17:46:08.328 | C 1638.88 | Destroyed the first execution and unmounted after resync |
| 17:46:08.900 | C 1639.45 | Detached the first namespace |
| 17:46:09.076 | A 263.35 | Withdrew the export |
| 17:46:09.503 | A 263.78 | Demoted A |
| 17:46:09.943 | B 189.49 | Promoted B |
| 17:47:22.505 | C 1713.05 | Replacement healthy on the existing filesystem |
| 17:47:23.002 | A 337.27 | Disconnected the new secondary |
| 17:47:34.949 | C 1725.49 | Verified resume at 30% and software transcode on B |
| 17:47:44.880 | A 359.15 | Checked the filesystem after shutdown |
| 17:47:47.035 | B 286.58 | Confirmed identical filesystem bytes after shutdown |

The installed replica had SHA-256
`581732cfe9ca27a17c33854d8d598265717c0439e63b24f23a83c39238ef5006`.
The playback script retained its previous digest. The two cold copies
of this run’s filesystem had SHA-256
`1b32b162d60bb3e9500260240e470fea3d69e704603ba55cdc3fcef3ad0f2e50`.
