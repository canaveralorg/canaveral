use super::*;
use crate::ingress_deadline::{boot_cutoff, wall_cutoff};
use std::fmt::Write as _;

const ATTACHMENT_SERVICE: &str = "canaveral-ingress";
const TABLE: &str = "cnv_ingress";
const OWNER: &str = "canaveral:ingress";

pub(super) fn is_ingress(endpoint: &Endpoint) -> bool {
    endpoint.spec.service.as_str() == ATTACHMENT_SERVICE
}

impl Subnet {
    /// Whether a routed project slice and an address share a project prefix.
    pub fn routed_project_contains(self, address: Ipv4Addr) -> bool {
        self.routed() && policy::project_prefix(self).contains(address)
    }
}

impl NetNamespace {
    /// Keep a private ingress namespace alive with its descriptor. No mount
    /// or process pins it after an executor crash.
    pub fn ingress() -> Result<Self, Error> {
        std::thread::Builder::new()
            .name("ingress-netns".into())
            .spawn(|| {
                // Only this dedicated thread changes network namespace.
                #[allow(deprecated)]
                rustix::thread::unshare(rustix::thread::UnshareFlags::NEWNET)
                    .map_err(std::io::Error::from)?;
                Self::new(File::open("/proc/thread-self/ns/net")?)
            })?
            .join()
            .map_err(|_| Error::Engine)?
    }

    pub fn descriptor(&self) -> Result<File, Error> {
        self.identity()?;
        Ok(self.0.try_clone()?)
    }
}

impl Linux {
    fn ingress_nft(
        &self,
        target: &NetNamespace,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        target.identity()?;
        self.config.nft.verify()?;
        self.config.nsenter.verify()?;
        let access = format!("--net={}", target.proc_path());
        let executable = self.config.nft.path.to_str().ok_or(Error::Engine)?;
        let mut command = vec![access.as_str(), "--", executable];
        command.extend_from_slice(args);
        self.config.nsenter.run(&command, input)
    }

    fn gate(
        &self,
        target: &NetNamespace,
        address: Ipv4Addr,
        peer: Option<&str>,
        destinations: &BTreeMap<SocketAddrV4, Option<Deadline>>,
        fresh: Deadline,
        deadline: Deadline,
    ) -> Result<(BTreeMap<SocketAddrV4, Deadline>, Deadline), Error> {
        let epoch = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| Error::Engine)
        };
        let wall = epoch()?;
        let now = self.now()?;
        let remaining = deadline.millis.get().saturating_sub(now.millis.get());
        let incoming = fresh.millis.get().saturating_sub(now.millis.get());
        if !destinations.is_empty()
            && (peer.is_none()
                || deadline.clock != now.clock
                || fresh.clock != now.clock
                || incoming < 1_000
                || incoming > remaining
                || destinations
                    .values()
                    .flatten()
                    .any(|own| own.clock != now.clock))
        {
            return Err(Error::Engine);
        }
        let cutoff = wall_cutoff(wall, remaining).ok_or(Error::Engine)?;
        // A destination with its own admission cutoff never gets a later
        // one. If that cutoff passed during preparation, it is not installed.
        let mut admissions = BTreeMap::new();
        for (destination, own) in destinations {
            if own.is_some_and(|own| own.millis <= now.millis) {
                continue;
            }
            let requested = own.map_or(fresh, |own| Deadline {
                millis: own.millis.min(fresh.millis),
                ..fresh
            });
            let left = requested.millis.get().saturating_sub(now.millis.get());
            let new_cutoff = wall_cutoff(wall, left).ok_or(Error::Engine)?;
            admissions.insert(*destination, (requested, new_cutoff));
        }
        let tables = self.ingress_nft(target, &["-j", "list", "ruleset"], None)?;
        let entries = nft_entries(&tables)?;
        let mut rules = String::new();
        if let Some(table) = entries
            .iter()
            .filter_map(|entry| entry.get("table"))
            .find(|table| table["family"] == "inet" && table["name"] == TABLE)
        {
            if table["comment"] != OWNER {
                return Err(Error::Engine);
            }
            writeln!(rules, "delete table inet {TABLE}").unwrap();
        }
        rules.push_str(&render(address, peer, &admissions, remaining, cutoff));
        let expected = if peer.is_some() && !admissions.is_empty() {
            admissions.len() + 2
        } else {
            0
        };
        if let Err(error) = self.apply_gate(target, &rules, expected) {
            // The installed rules are unknown. Every accept rule needs the
            // set, so emptying it closes the gate.
            let _ = self.ingress_nft(target, &["flush", "set", "inet", TABLE, "backends"], None);
            return Err(error);
        }
        if admissions.is_empty() {
            return Ok((BTreeMap::new(), deadline));
        }
        let boot = self.now()?;
        let wall = epoch()?;
        let installed = |requested: Deadline, cutoff| Deadline {
            clock: requested.clock,
            millis: requested.millis.min(
                NonZeroU64::new(boot_cutoff(boot.millis.get(), wall, cutoff))
                    .unwrap_or(NonZeroU64::MIN),
            ),
        };
        Ok((
            admissions
                .into_iter()
                .map(|(destination, (requested, cutoff))| {
                    (destination, installed(requested, cutoff))
                })
                .collect(),
            installed(deadline, cutoff),
        ))
    }

    fn apply_gate(&self, target: &NetNamespace, rules: &str, expected: usize) -> Result<(), Error> {
        self.ingress_nft(target, &["-f", "-"], Some(rules.as_bytes()))?;
        let read_back = self.ingress_nft(target, &["-j", "list", "table", "inet", TABLE], None)?;
        let entries = nft_entries(&read_back)?;
        let owned = entries
            .iter()
            .any(|entry| entry["table"]["comment"] == OWNER);
        let policies = entries
            .iter()
            .filter(|entry| {
                let chain = &entry["chain"];
                chain["policy"] == "drop"
                    && chain["name"] == chain["hook"]
                    && matches!(chain["name"].as_str(), Some("input" | "forward" | "output"))
            })
            .count();
        let count = entries
            .iter()
            .filter(|entry| entry.get("rule").is_some())
            .count();
        if !owned || policies != 3 || count != expected {
            return Err(Error::Engine);
        }
        Ok(())
    }

    /// Delete destinations from the installed set. Nothing is added and no
    /// cutoff moves, so this can only remove authority.
    fn ungate(
        &self,
        target: &NetNamespace,
        destinations: &BTreeSet<SocketAddrV4>,
    ) -> Result<(), Error> {
        let elements = destinations
            .iter()
            .map(|destination| format!("{} . {}", destination.ip(), destination.port()))
            .collect::<Vec<_>>()
            .join(", ");
        let rules = format!("delete element inet {TABLE} backends {{ {elements} }}\n");
        self.ingress_nft(target, &["-f", "-"], Some(rules.as_bytes()))?;
        Ok(())
    }
}

fn nft_entries(bytes: &[u8]) -> Result<Vec<serde_json::Value>, Error> {
    let mut json: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Error::Engine)?;
    match json["nftables"].take() {
        serde_json::Value::Array(entries) => Ok(entries),
        _ => Err(Error::Engine),
    }
}

fn render(
    address: Ipv4Addr,
    peer: Option<&str>,
    destinations: &BTreeMap<SocketAddrV4, (Deadline, u64)>,
    remaining: u64,
    cutoff: u64,
) -> String {
    let mut rules = format!("table inet {TABLE} {{\n comment \"{OWNER}\"\n");
    if !destinations.is_empty() {
        rules.push_str(
            " set backends { type ipv4_addr . inet_service; flags timeout; elements = { ",
        );
        for (index, destination) in destinations.keys().enumerate() {
            if index != 0 {
                rules.push_str(", ");
            }
            write!(
                rules,
                "{} . {} timeout {remaining}ms",
                destination.ip(),
                destination.port()
            )
            .unwrap();
        }
        rules.push_str(" }; }\n");
    }
    for hook in ["input", "forward", "output"] {
        writeln!(
            rules,
            " chain {hook} {{ type filter hook {hook} priority -100; policy drop;"
        )
        .unwrap();
        if let Some(peer) = peer.filter(|_| !destinations.is_empty()) {
            match hook {
                "input" => writeln!(rules, "  iifname \"{peer}\" ip daddr {address} ip saddr . tcp sport @backends ct state established meta time < {cutoff} accept").unwrap(),
                "output" => {
                    // Each admission rule also needs set membership, so
                    // deleting an element closes it.
                    for (destination, (_, new_cutoff)) in destinations {
                        let (ip, port) = (destination.ip(), destination.port());
                        writeln!(rules, "  oifname \"{peer}\" ip saddr {address} ip daddr {ip} tcp dport {port} ip daddr . tcp dport @backends ct state new meta time < {new_cutoff} accept").unwrap();
                    }
                    writeln!(rules, "  oifname \"{peer}\" ip saddr {address} ip daddr . tcp dport @backends ct state established meta time < {cutoff} accept").unwrap();
                }
                _ => {}
            }
        }
        rules.push_str(" }\n");
    }
    rules.push_str("}\n");
    rules
}

impl ProjectNetworks<Linux> {
    /// Reserve no extra address. The caller supplies the committed source
    /// and exact routed generation of this publication.
    pub fn ensure_ingress(
        &mut self,
        network: Network,
        subnet: Subnet,
        floors: &AuthorityFloors,
    ) -> Result<(), Error> {
        if let Some(existing) = self.active_subnet(network, floors)? {
            return if existing == subnet {
                Ok(())
            } else {
                Err(Error::Engine)
            };
        }
        self.routed_boundary(subnet)?;
        match self.ingress_operation(
            network,
            &Command::EnsureRouted(network, subnet),
            None,
            floors,
        )? {
            Outcome::Ensured(installed) if installed == subnet => Ok(()),
            _ => Err(Error::Engine),
        }
    }

    pub fn attach_ingress(
        &mut self,
        mut spec: AttachmentSpec,
        source: Ipv4Addr,
        target: &NetNamespace,
        floors: &AuthorityFloors,
    ) -> Result<AttachmentHandle, Error> {
        let deadline = spec.deadline.ok_or(Error::Engine)?;
        spec.service = ATTACHMENT_SERVICE.to_owned().try_into()?;
        spec.egress = Egress::None;
        self.engine
            .gate(target, source, None, &BTreeMap::new(), deadline, deadline)?;
        let network = spec.network;
        match self.ingress_operation(
            network,
            &Command::AttachRouted(spec, source),
            Some(target),
            floors,
        )? {
            Outcome::Attached(handle, address) if address == source => Ok(handle),
            _ => Err(Error::Engine),
        }
    }

    pub fn ingress_endpoint(
        &mut self,
        network: Network,
        assignment: AssignmentId,
        floors: &AuthorityFloors,
    ) -> Result<Option<Endpoint>, Error> {
        self.refresh(floors)?;
        if self.state.pending.contains_key(&network.project) {
            self.recover_inventory(self.engine.now()?)?;
        }
        if self.authority_held || self.state.pending.contains_key(&network.project) {
            return Err(Error::Engine);
        }
        let Some(project) = self.state.projects.get(&network.project) else {
            return Ok(None);
        };
        if project.network != network || project.removed {
            return Ok(None);
        }
        let endpoint = project
            .endpoints
            .values()
            .find(|endpoint| endpoint.spec.assignment == assignment);
        if endpoint.is_some_and(|endpoint| !is_ingress(endpoint)) {
            return Err(Error::Engine);
        }
        Ok(endpoint.cloned())
    }

    /// The namespace gate confines traffic even if the proxy attempts the
    /// wrong port. A destination may carry its own earlier admission cutoff,
    /// which does not shorten established flows. Return each installed
    /// destination's admission cutoff and the flow cutoff after reading back
    /// the installed rules.
    pub fn gate_ingress(
        &mut self,
        endpoint: &Endpoint,
        target: &NetNamespace,
        destinations: &BTreeMap<SocketAddrV4, Option<Deadline>>,
        fresh: Deadline,
        deadline: Deadline,
        floors: &AuthorityFloors,
    ) -> Result<(BTreeMap<SocketAddrV4, Deadline>, Deadline), Error> {
        let network = endpoint.spec.network;
        let found = self.ingress_endpoint(network, endpoint.spec.assignment, floors)?;
        if found.as_ref() != Some(endpoint)
            || endpoint.state == EndpointState::Fenced
            || endpoint
                .spec
                .deadline
                .is_none_or(|held| held.clock != deadline.clock || held.millis < deadline.millis)
            || destinations.keys().any(|destination| {
                destination.port() == 0
                    || !self
                        .state
                        .projects
                        .get(&network.project)
                        .is_some_and(|project| {
                            project.subnet.routed_project_contains(*destination.ip())
                        })
                    || *destination.ip() == endpoint.address
            })
        {
            return Err(Error::Engine);
        }
        let names = Names::new(self.state.root, network);
        let port = names.port(endpoint);
        let host_links = self.engine.links()?;
        if !self.engine.port(&names, &port, &host_links)?
            || !host_links
                .iter()
                .any(|link| link.ifname == port.name && link.is_up())
        {
            return Err(Error::Engine);
        }
        let peer = peer_name(&port);
        let links: Vec<Link> = serde_json::from_slice(
            &self
                .engine
                .guest(target, &["-j", "-d", "link", "show", "dev", &peer])?,
        )
        .map_err(|_| Error::Engine)?;
        if !links
            .iter()
            .any(|link| link.ifalias.as_deref() == Some(&names.port_label(&port)) && link.is_up())
        {
            return Err(Error::Engine);
        }
        self.engine.gate(
            target,
            endpoint.address,
            Some(&peer),
            destinations,
            fresh,
            deadline,
        )
    }

    /// Close destinations of an installed gate without renewing anything.
    pub fn revoke_ingress(
        &mut self,
        target: &NetNamespace,
        destinations: &BTreeSet<SocketAddrV4>,
    ) -> Result<(), Error> {
        if destinations.is_empty() {
            return Ok(());
        }
        self.engine.ungate(target, destinations)
    }

    /// Whether ingress can reach `address` through this exact attachment of
    /// a replica on this host: live, routed, and behind its own port, which
    /// is up. It does not say the replica is ready. The caller must hold a
    /// fresh passing observation of it, and control must list it as a
    /// backend.
    pub fn ingress_local_attachment(
        &mut self,
        network: Network,
        handle: AttachmentHandle,
        address: Ipv4Addr,
        floors: &AuthorityFloors,
    ) -> Result<bool, Error> {
        let Some(endpoint) = self.routed_attachment(network, handle, address, floors)? else {
            return Ok(false);
        };
        if is_ingress(&endpoint) {
            return Ok(false);
        }
        let names = Names::new(self.state.root, network);
        let port = names.port(&endpoint);
        let links = self.engine.links()?;
        Ok(self.engine.port(&names, &port, &links)?
            && links
                .iter()
                .any(|link| link.ifname == port.name && link.is_up()))
    }

    pub fn detach_ingress(
        &mut self,
        network: Network,
        subnet: Subnet,
        assignment: AssignmentId,
        source: Ipv4Addr,
        floors: &AuthorityFloors,
    ) -> Result<bool, Error> {
        if let Some(endpoint) = self.ingress_endpoint(network, assignment, floors)? {
            if endpoint.address != source {
                return Err(Error::Engine);
            }
            let handle = endpoint.handle;
            let proof = DetachProof {
                retired: handle,
                evidence: network.generation,
            };
            if self.ingress_operation(network, &Command::Detach(handle, proof), None, floors)?
                != Outcome::Detached
            {
                return Ok(false);
            }
        }
        self.cleanup_slice(network, subnet, Some(source), floors)
    }

    fn ingress_operation(
        &mut self,
        network: Network,
        command: &Command,
        target: Option<&NetNamespace>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        self.refresh(floors)?;
        let now = self.engine.now()?;
        if self.state.pending.contains_key(&network.project) {
            self.recover_inventory(now)?;
        }
        if self.authority_held
            || self.state.pending.contains_key(&network.project)
            || self
                .state
                .fences
                .values()
                .any(|(held, _)| held.project == network.project)
        {
            return Err(Error::AuthorityFloor);
        }
        let identity = target.map(NetNamespace::identity).transpose()?;
        let (effect, committed, success) = self
            .plan(command, identity, target, now)
            .map_err(|_| Error::Engine)?;
        let before = self.before(network.project);
        let after = committed.installed();
        self.state.pending.insert(
            network.project,
            Pending {
                id: None,
                effect: effect.clone(),
                committed,
                success,
            },
        );
        self.save()?;
        self.dispatch()?;
        if self
            .engine
            .apply(self.state.root, &effect, before.as_ref(), &after, target)?
            != Confirmation::Confirmed
        {
            return Err(Error::Engine);
        }
        self.complete(network.project)
    }
}
