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

    fn ingress_table(&self, target: &NetNamespace) -> Result<Vec<serde_json::Value>, Error> {
        nft_entries(&self.ingress_nft(target, &["-j", "list", "table", "inet", TABLE], None)?)
    }

    fn gate(
        &self,
        target: &NetNamespace,
        address: Ipv4Addr,
        peer: Option<&str>,
        destinations: &BTreeMap<SocketAddrV4, Option<Deadline>>,
        fresh: Deadline,
        deadline: Deadline,
    ) -> Result<(BTreeMap<SocketAddrV4, Deadline>, Deadline), GateFailure> {
        let unchanged = |error: Error| -> GateFailure { (error, None) };
        let tables = self
            .ingress_nft(target, &["-j", "list", "ruleset"], None)
            .map_err(unchanged)?;
        let replace = ours(&nft_entries(&tables).map_err(unchanged)?).map_err(unchanged)?;
        // Sample both clocks after the listing and just before the change.
        // Each kernel timeout starts when the change commits, so it can end
        // only that short preparation later than requested.
        let wall = epoch().map_err(unchanged)?;
        let now = self.now().map_err(unchanged)?;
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
            return Err(unchanged(Error::Engine));
        }
        let cutoff = wall_cutoff(wall, remaining).ok_or_else(|| unchanged(Error::Engine))?;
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
            let new_cutoff = wall_cutoff(wall, left).ok_or_else(|| unchanged(Error::Engine))?;
            admissions.insert(*destination, (requested, left, new_cutoff));
        }
        let mut rules = String::new();
        if replace {
            writeln!(rules, "delete table inet {TABLE}").unwrap();
        }
        let timers: BTreeMap<_, _> = admissions
            .iter()
            .map(|(destination, (_, left, new_cutoff))| (*destination, (*left, *new_cutoff)))
            .collect();
        rules.push_str(&render(address, peer, &timers, remaining, cutoff));
        let expected = if peer.is_some() && !admissions.is_empty() {
            admissions.len() + 2
        } else {
            0
        };
        // From here the change may have committed even if a step reports a
        // failure. Close the gate rather than guess what it holds.
        let installed = self
            .apply_gate(target, &rules, expected)
            .and_then(|()| Ok((self.now()?, epoch()?)));
        let (boot, wall) = match installed {
            Ok(clocks) => clocks,
            Err(error) => return Err((error, Some(self.close_gate(target)))),
        };
        if admissions.is_empty() {
            return Ok((BTreeMap::new(), deadline));
        }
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
                .map(|(destination, (requested, _, cutoff))| {
                    (destination, installed(requested, cutoff))
                })
                .collect(),
            installed(deadline, cutoff),
        ))
    }

    fn apply_gate(&self, target: &NetNamespace, rules: &str, expected: usize) -> Result<(), Error> {
        self.ingress_nft(target, &["-f", "-"], Some(rules.as_bytes()))?;
        let entries = self.ingress_table(target)?;
        let count = entries
            .iter()
            .filter(|entry| entry.get("rule").is_some())
            .count();
        if !owned(&entries) || drop_policies(&entries) != 3 || count != expected {
            return Err(Error::Engine);
        }
        Ok(())
    }

    /// Close a gate whose contents are unknown and confirm it admits nothing:
    /// replace the table with one that has no accept rule, or failing that,
    /// empty its sets. A foreign table is never touched. `Absent` means a
    /// read back confirmed the closure, `Unknown` that it could not.
    fn close_gate(&self, target: &NetNamespace) -> Confirmation {
        if self.replace_closed(target).is_ok() {
            return Confirmation::Absent;
        }
        match self.ingress_table(target) {
            Ok(entries) if admits_nothing(&entries) => return Confirmation::Absent,
            Ok(entries) if owned(&entries) => {}
            _ => return Confirmation::Unknown,
        }
        // Every accept rule needs a member of `backends`. Flush each set on
        // its own so one missing set cannot keep the other.
        for set in ["backends", "admit"] {
            let _ = self.ingress_nft(target, &["flush", "set", "inet", TABLE, set], None);
        }
        match self.ingress_table(target) {
            Ok(entries) if admits_nothing(&entries) => Confirmation::Absent,
            _ => Confirmation::Unknown,
        }
    }

    fn replace_closed(&self, target: &NetNamespace) -> Result<(), Error> {
        let tables = self.ingress_nft(target, &["-j", "list", "ruleset"], None)?;
        let mut rules = String::new();
        if ours(&nft_entries(&tables)?)? {
            writeln!(rules, "delete table inet {TABLE}").unwrap();
        }
        rules.push_str(&render(Ipv4Addr::UNSPECIFIED, None, &BTreeMap::new(), 0, 0));
        self.apply_gate(target, &rules, 0)
    }

    /// Close every flow to `closed` and narrow new admission to `narrowed`,
    /// each to its boot clock cutoff, or at once if that has passed. Nothing
    /// is renewed: a narrowed member is replaced only by one that expires no
    /// later, and no rule's wall cutoff moves. A member that is already gone
    /// counts as done once a read back shows it absent.
    fn ungate(
        &self,
        target: &NetNamespace,
        closed: &BTreeSet<SocketAddrV4>,
        narrowed: &BTreeMap<SocketAddrV4, Deadline>,
    ) -> Result<(), Error> {
        let (mut closed, mut narrowed) = (closed.clone(), narrowed.clone());
        for _ in 0..2 {
            if closed.is_empty() && narrowed.is_empty() {
                return Ok(());
            }
            if self.revoke_once(target, &closed, &narrowed).is_ok() {
                return Ok(());
            }
            // A member that expired meanwhile aborts the whole transaction,
            // and a failure can also follow a commit. Retry what remains.
            let entries = self.ingress_table(target)?;
            if !owned(&entries) {
                return Err(Error::Engine);
            }
            let backends = members(&entries, "backends").ok_or(Error::Engine)?;
            let admit = members(&entries, "admit").ok_or(Error::Engine)?;
            closed.retain(|destination| backends.contains(destination));
            // Admission also needs a member of `backends`.
            narrowed.retain(|destination, _| {
                admit.contains(destination) && backends.contains(destination)
            });
        }
        if closed.is_empty() && narrowed.is_empty() {
            Ok(())
        } else {
            Err(Error::Engine)
        }
    }

    fn revoke_once(
        &self,
        target: &NetNamespace,
        closed: &BTreeSet<SocketAddrV4>,
        narrowed: &BTreeMap<SocketAddrV4, Deadline>,
    ) -> Result<(), Error> {
        let element =
            |destination: &SocketAddrV4| format!("{} . {}", destination.ip(), destination.port());
        let list = |destinations: Vec<String>| destinations.join(", ");
        let mut rules = String::new();
        if !closed.is_empty() {
            let elements = list(closed.iter().map(element).collect());
            writeln!(
                rules,
                "delete element inet {TABLE} backends {{ {elements} }}"
            )
            .unwrap();
        }
        if !narrowed.is_empty() {
            let now = self.now()?;
            let elements = list(narrowed.keys().map(element).collect());
            writeln!(rules, "delete element inet {TABLE} admit {{ {elements} }}").unwrap();
            let shorter: Vec<_> = narrowed
                .iter()
                .filter(|(_, until)| until.clock == now.clock)
                .filter_map(|(destination, until)| {
                    let left = until.millis.get().checked_sub(now.millis.get())?;
                    (left > 0).then(|| format!("{} timeout {left}ms", element(destination)))
                })
                .collect();
            if !shorter.is_empty() {
                let elements = list(shorter);
                writeln!(rules, "add element inet {TABLE} admit {{ {elements} }}").unwrap();
            }
        }
        self.ingress_nft(target, &["-f", "-"], Some(rules.as_bytes()))?;
        Ok(())
    }
}

/// What a failed gate change left in the kernel. `None`: it failed before any
/// change, so the earlier installation stands as it was. `Some(Absent)`: a
/// change may have committed, and the gate was then closed and read back
/// admitting nothing. `Some(Unknown)`: neither could be confirmed, so the gate
/// may still admit what an earlier or the failed installation allowed, up to
/// that installation's own cutoffs.
pub type GateFailure = (Error, Option<Confirmation>);

fn epoch() -> Result<std::time::Duration, Error> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Error::Engine)
}

fn nft_entries(bytes: &[u8]) -> Result<Vec<serde_json::Value>, Error> {
    let mut json: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Error::Engine)?;
    match json["nftables"].take() {
        serde_json::Value::Array(entries) => Ok(entries),
        _ => Err(Error::Engine),
    }
}

/// Whether a full ruleset holds our table. A foreign table of that name is
/// refused.
fn ours(entries: &[serde_json::Value]) -> Result<bool, Error> {
    match entries
        .iter()
        .filter_map(|entry| entry.get("table"))
        .find(|table| table["family"] == "inet" && table["name"] == TABLE)
    {
        Some(table) if table["comment"] != OWNER => Err(Error::Engine),
        found => Ok(found.is_some()),
    }
}

fn owned(entries: &[serde_json::Value]) -> bool {
    entries
        .iter()
        .any(|entry| entry["table"]["comment"] == OWNER)
}

fn drop_policies(entries: &[serde_json::Value]) -> usize {
    entries
        .iter()
        .filter(|entry| {
            let chain = &entry["chain"];
            chain["policy"] == "drop"
                && chain["name"] == chain["hook"]
                && matches!(chain["name"].as_str(), Some("input" | "forward" | "output"))
        })
        .count()
}

/// The members of one of our sets as read back, or `None` if any member does
/// not parse. A missing set has none.
fn members(entries: &[serde_json::Value], name: &str) -> Option<BTreeSet<SocketAddrV4>> {
    let mut found = BTreeSet::new();
    for set in entries
        .iter()
        .filter_map(|entry| entry.get("set"))
        .filter(|set| set["table"] == TABLE && set["name"] == name)
    {
        let elements = set.get("elem").and_then(serde_json::Value::as_array);
        for element in elements.map(Vec::as_slice).unwrap_or_default() {
            // A member with a timeout wraps its value.
            let value = element.get("elem").map_or(element, |inner| &inner["val"]);
            let [ip, port] = value["concat"].as_array()?.as_slice() else {
                return None;
            };
            let ip = ip.as_str()?.parse().ok()?;
            let port = u16::try_from(port.as_u64()?).ok()?;
            found.insert(SocketAddrV4::new(ip, port));
        }
    }
    Some(found)
}

/// Whether a read back table admits nothing: ours, dropping by default on
/// every hook, and every rule needs a member of an empty `backends` set.
fn admits_nothing(entries: &[serde_json::Value]) -> bool {
    owned(entries)
        && drop_policies(entries) == 3
        && entries
            .iter()
            .filter_map(|entry| entry.get("rule"))
            .all(|rule| rule["expr"].to_string().contains("\"@backends\""))
        && members(entries, "backends").is_some_and(|members| members.is_empty())
}

fn render(
    address: Ipv4Addr,
    peer: Option<&str>,
    destinations: &BTreeMap<SocketAddrV4, (u64, u64)>,
    remaining: u64,
    cutoff: u64,
) -> String {
    let mut rules = format!("table inet {TABLE} {{\n comment \"{OWNER}\"\n");
    if !destinations.is_empty() {
        // Membership expires on the kernel's own timer, so a wall clock step
        // back cannot reopen it. Every accept rule also checks its wall
        // cutoff, so a step forward closes it early. `backends` bounds every
        // flow and `admit` bounds new connections only.
        let timed = |timeout: fn(&(u64, u64), u64) -> u64| {
            destinations
                .iter()
                .map(|(destination, timers)| {
                    format!(
                        "{} . {} timeout {}ms",
                        destination.ip(),
                        destination.port(),
                        timeout(timers, remaining)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        for (name, elements) in [
            ("backends", timed(|_, remaining| remaining)),
            ("admit", timed(|(left, _), _| *left)),
        ] {
            writeln!(
                rules,
                " set {name} {{ type ipv4_addr . inet_service; flags timeout; elements = {{ {elements} }}; }}"
            )
            .unwrap();
        }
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
                    // Each admission rule also needs a member of both sets,
                    // so deleting one closes it.
                    for (destination, (_, new_cutoff)) in destinations {
                        let (ip, port) = (destination.ip(), destination.port());
                        writeln!(rules, "  oifname \"{peer}\" ip saddr {address} ip daddr {ip} tcp dport {port} ip daddr . tcp dport @backends ip daddr . tcp dport @admit ct state new meta time < {new_cutoff} accept").unwrap();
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
            .gate(target, source, None, &BTreeMap::new(), deadline, deadline)
            .map_err(|(error, _)| error)?;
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
    /// the installed rules. A failure also says what the kernel gate holds:
    /// unchanged, read back closed, or unknown until a later
    /// [`Self::close_ingress`] confirms it closed.
    pub fn gate_ingress(
        &mut self,
        endpoint: &Endpoint,
        target: &NetNamespace,
        destinations: &BTreeMap<SocketAddrV4, Option<Deadline>>,
        fresh: Deadline,
        deadline: Deadline,
        floors: &AuthorityFloors,
    ) -> Result<(BTreeMap<SocketAddrV4, Deadline>, Deadline), GateFailure> {
        let peer = self
            .ingress_peer(endpoint, target, destinations, deadline, floors)
            .map_err(|error| (error, None))?;
        self.engine.gate(
            target,
            endpoint.address,
            Some(&peer),
            destinations,
            fresh,
            deadline,
        )
    }

    /// The gate's peer link, after checking the endpoint, its port and the
    /// destinations. This changes nothing.
    fn ingress_peer(
        &mut self,
        endpoint: &Endpoint,
        target: &NetNamespace,
        destinations: &BTreeMap<SocketAddrV4, Option<Deadline>>,
        deadline: Deadline,
        floors: &AuthorityFloors,
    ) -> Result<String, Error> {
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
        Ok(peer)
    }

    /// Close every flow to `closed`, and narrow new admission to each of
    /// `narrowed` to its own earlier cutoff, without renewing anything.
    /// Established flows to a narrowed destination keep their cutoff.
    pub fn revoke_ingress(
        &mut self,
        target: &NetNamespace,
        closed: &BTreeSet<SocketAddrV4>,
        narrowed: &BTreeMap<SocketAddrV4, Deadline>,
    ) -> Result<(), Error> {
        self.engine.ungate(target, closed, narrowed)
    }

    /// Confirm that an ingress gate admits nothing, closing it if needed.
    /// This renews nothing and never touches a foreign table. An error means
    /// the closure is not confirmed.
    pub fn close_ingress(&mut self, target: &NetNamespace) -> Result<(), Error> {
        match self.engine.close_gate(target) {
            Confirmation::Absent => Ok(()),
            _ => Err(Error::Engine),
        }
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
