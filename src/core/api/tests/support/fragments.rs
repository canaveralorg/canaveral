// Owner fragments used by both the API and daemon binding tests.
pub(super) const FRAGMENTS: &[(&str, &str)] = &[
    ("root", include_str!("../../../api/root.yaml")),
    ("access", include_str!("../../../access/api/access.yaml")),
    (
        "cluster",
        include_str!("../../../cluster/placement/api/cluster.yaml"),
    ),
    (
        "compute",
        include_str!("../../../compute/domain/api/compute.yaml"),
    ),
    (
        "container",
        include_str!("../../../compute/backends/container/domain/api/container.yaml"),
    ),
    (
        "environment",
        include_str!("../../../compute/environments/api/environment.yaml"),
    ),
    (
        "foundation",
        include_str!("../../../foundation/api/foundation.yaml"),
    ),
    (
        "identity",
        include_str!("../../../access/identity/api/identity.yaml"),
    ),
    (
        "network",
        include_str!("../../../networking/domain/api/network.yaml"),
    ),
    (
        "storage",
        include_str!("../../../storage/domain/api/storage.yaml"),
    ),
];
