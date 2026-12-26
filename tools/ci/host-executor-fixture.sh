#!/usr/bin/env bash
set -euo pipefail

CNV_CONTAINER_FIXTURE_LOGS=1
source tools/ci/container-fixture.sh

cc -std=c17 -O2 -Wall -Wextra -Werror -static -o "$downloads/host-http" \
  src/core/compute/backends/container/tests/fixtures/host_http.c
sudo install -m 0755 -- "$downloads/host-http" "$fixture/host-http"

test_bin=$(
  cargo test -p canaverald --features native-host-fixture --bin canaverald --locked --no-run --message-format=json |
    node -e '
      const messages = require("node:fs").readFileSync(0, "utf8").trim().split("\n").map(line => JSON.parse(line));
      for (const message of messages)
        if (message.reason === "compiler-message" && message.message.rendered)
          process.stderr.write(message.message.rendered);
      const target = messages.find(message => message.reason === "compiler-artifact" &&
        message.target.name === "canaverald" && message.profile.test && message.executable);
      if (!target) process.exit(1);
      console.log(target.executable);
    '
)
# The private bind mount must also be visible to this fixture's containerd.
# Neither the controller nor another service can choose the source path.
sudo install -d -m 0700 -- "$fixture/service-mounts"
sudo mount --bind "$fixture/service-mounts" "$fixture/service-mounts"
sudo mount --make-private "$fixture/service-mounts"
for case_name in \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_stops_when_its_control_grants_end \
  node_enrolment::control::renewal_tests::host_executor_native::enrolled_container_reopens_its_managed_volume_after_exit
do
  # Match the fixture's distinct owner even if the second case fails.
  if [[ $case_name == *::enrolled_container_reopens_its_managed_volume_after_exit ]]; then
    namespace=org-00000000000000000000000000000002
  fi
  sudo -n env "CNV_CONTAINER_FIXTURE=$CNV_CONTAINER_FIXTURE" unshare --net -- sh -ec '
    ip link set lo up
    sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.default.rp_filter=0 net.ipv4.conf.all.rp_filter=0
    if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
      sysctl -qw net.bridge.bridge-nf-call-iptables=0
    fi
    exec "$1" --exact "$2" --ignored --nocapture
  ' fixture "$test_bin" "$case_name"
  check_container_fixture_cleanup
done

for ingress_case in \
  node_enrolment::executor::worker::ingress::native::routed_ingress_admits_exact_ports_and_withdraws_before_address_reuse \
  node_enrolment::executor::worker::ingress::native::routed_ingress_expires_a_missed_revocation_and_reopens_only_retained_backends
do
  # The ingress driver refuses the default limits under a 1024 descriptor limit.
  sudo -n env CNV_INGRESS_FIXTURE=1 unshare --net -- sh -ec '
    ulimit -n 65536
    ip link set lo up
    if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
      sysctl -qw net.bridge.bridge-nf-call-iptables=0
    fi
    exec "$1" --exact "$2" --ignored --nocapture
  ' fixture "$test_bin" "$ingress_case"
done

"$test_bin" node_enrolment::executor::worker::ingress::tests:: --ignored
