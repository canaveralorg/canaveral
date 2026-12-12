import { ApiError } from "@canaveral/sdk";
import type { CanaveralClient, Schemas } from "@canaveral/sdk";
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { OperatorAccess, resolveOperatorError } from "../lib/operator-access";
import { bytes, enumLabel } from "./presentation";
import { Details, InputError, intent, Loading, problem, Section, ViewError } from "./shared";
import { Button } from "./ui/button";
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "./ui/dialog";

type Report = Schemas["NodeHardware"];
type Action = Schemas["NodePowerAction"];
type Receipt = Schemas["NodePowerReceipt"];
const actions = ["reboot", "shutdown"] as const satisfies readonly Action[];
const recordedBlocker = "A power request has already been recorded for this boot.";
const powerBlockers = new Map([
  ["already_requested", recordedBlocker],
  ["clustered", "Power controls require an installation with a single node."],
  ["control_set_unavailable", "The node could not verify the control set."],
  ["node_busy", "The node is busy or unavailable for power control."],
  ["power_service_unavailable", "The node’s power service is unavailable."],
  ["unsupported", "This node does not support power controls."],
]);

const number = new Intl.NumberFormat();
const reportedBytes = (amount: number | null) => amount == null ? "Unreported" : bytes(amount);

function sameReceipt(expected: Receipt, received: Receipt) {
  return received.nodeId === expected.nodeId && received.operationId === expected.operationId
    && received.action === expected.action && received.bootId === expected.bootId;
}

function HardwareDetails({ hardware }: { hardware: NonNullable<Report["hardware"]> }) {
  return <div className="grid gap-3 rounded-sm border p-3 [overflow-wrap:anywhere]">
    <Details entries={[
      ["CPU model", hardware.cpuModel ?? "Unreported"],
      ["Logical CPUs", number.format(hardware.logicalCpus)],
      ["Uptime", hardware.uptimeSeconds == null ? "Unreported" : number.format(hardware.uptimeSeconds) + " s"],
      ["Load average (1, 5, 15 min)", hardware.loadAverage?.map(value => number.format(value)).join(" / ") ?? "Unreported"],
      ["Total memory", reportedBytes(hardware.memoryTotalBytes)],
      ["Available memory", reportedBytes(hardware.memoryAvailableBytes)],
    ]} />
    <div className="grid gap-3 lg:grid-cols-3">
      <Section title="Disks">
        {hardware.disks.length ? <ul className="grid gap-1">{hardware.disks.map(disk =>
          <li key={disk.name}><strong>{disk.name}</strong> · {disk.model ?? "Unknown model"} · {reportedBytes(disk.sizeBytes)}</li>)}</ul> : "None reported"}
      </Section>
      <Section title="Network interfaces">
        {hardware.interfaces.length ? <ul className="grid gap-1">{hardware.interfaces.map(network =>
          <li key={network.name}><strong>{network.name}</strong> · {enumLabel(network.state)}{network.mac && <> · <code>{network.mac}</code></>}</li>)}</ul> : "None reported"}
      </Section>
      <Section title="Temperatures">
        {hardware.temperatures.length ? <ul className="grid gap-1">{hardware.temperatures.map((sensor, index) =>
          <li key={index}><strong>{sensor.name}</strong> · {number.format(sensor.milliCelsius / 1000)} °C</li>)}</ul> : "None reported"}
      </Section>
    </div>
  </div>;
}

export function NodeHardware({ client, node, available, signedOut }: {
  client: CanaveralClient; node: Schemas["Node"]; available: boolean; signedOut(): void;
}) {
  const operator = useContext(OperatorAccess);
  const target = useMemo(() => ({
    id: node.id, name: node.name, version: node.version, incarnation: node.cluster.incarnation,
    available: available && node.cluster.state === "active",
  }), [available, node.id, node.name, node.version, node.cluster.incarnation, node.cluster.state, client, operator]);
  const [liveTarget, setLiveTarget] = useState<typeof target>();
  const [snapshot, setSnapshot] = useState<{ target: typeof target; report: Report }>();
  const [readError, setReadError] = useState<{ error: unknown }>();
  const [busy, setBusy] = useState<"read" | "power">();
  const [confirmation, setConfirmation] = useState<{ action: Action; snapshot: NonNullable<typeof snapshot> }>();
  const [outcome, setOutcome] = useState<{ receipt: Receipt; status: "accepted" | "recorded" | "unknown" }>();
  const [refusal, setRefusal] = useState<string>();
  const pending = useRef<AbortController | undefined>(undefined);
  const refresh = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLButtonElement | undefined>(undefined);

  useLayoutEffect(() => () => {
    pending.current?.abort();
    pending.current = undefined;
  }, [client, operator]);

  const report = snapshot?.target === target ? snapshot.report : undefined;
  const last = report?.lastPowerOperation;
  const bootId = report?.bootId;
  const waitingForBoot = !!outcome && outcome.receipt.bootId === bootId;
  const recordedForBoot = !!last && last.bootId === bootId;
  const canPower = target.available && !!report?.powerAvailable && !!bootId
    && !waitingForBoot && !recordedForBoot && !busy;
  const canConfirm = canPower && confirmation?.snapshot === snapshot;

  const live = liveTarget === target;
  useEffect(() => {
    if (!live || !report || busy || confirmation || outcome || !target.available) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void load(true);
    }, 5000);
    return () => window.clearInterval(timer);
  }, [live, report, busy, confirmation, outcome, target]);

  function begin() {
    if (!operator || operator.signal.aborted || pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    return AbortSignal.any([controller.signal, operator.signal]);
  }

  function finish(signal: AbortSignal) {
    if (signal.aborted) return;
    pending.current = undefined;
    setBusy(undefined);
  }

  async function handleAccessError(error: unknown) {
    await resolveOperatorError(operator, error);
    if (error instanceof ApiError && error.status === 401) signedOut();
  }

  async function load(background = false) {
    const signal = begin();
    if (!signal) return;
    if (!background) setSnapshot(undefined);
    setReadError(undefined);
    setBusy("read");
    try {
      const { data } = await client.getNodeHardware({ nodeId: target.id, signal });
      if (signal.aborted) return;
      if (data.nodeId !== target.id || (data.lastPowerOperation && data.lastPowerOperation.nodeId !== target.id)) {
        throw new InputError("The hardware response identifies a different node.");
      }
      setSnapshot({ target, report: data });
      setRefusal(undefined);
      const observed = data.lastPowerOperation;
      if (observed) {
        setOutcome(previous => previous?.status === "unknown" && sameReceipt(previous.receipt, observed)
          ? { receipt: observed, status: "recorded" } : previous);
      }
    } catch (error) {
      if (signal.aborted) return;
      await handleAccessError(error);
      if (!signal.aborted) {
        setSnapshot(undefined);
        setLiveTarget(undefined);
        setReadError({ error });
      }
    } finally {
      finish(signal);
    }
  }

  async function requestPower() {
    if (!confirmation || !canConfirm || !bootId) return;
    const { action } = confirmation;
    const request = intent();
    const signal = begin();
    if (!signal) return;
    const expected = { nodeId: target.id, ...request, action, bootId };
    setLiveTarget(undefined);
    setBusy("power");
    setSnapshot(undefined);
    setConfirmation(undefined);
    setRefusal(undefined);
    setOutcome(undefined);
    try {
      const { data } = await client.requestNodePower({ nodeId: target.id, ...request, body: { action, bootId }, signal });
      if (signal.aborted) return;
      setOutcome({ receipt: expected, status: sameReceipt(expected, data) ? "accepted" : "unknown" });
    } catch (error) {
      if (signal.aborted) return;
      await handleAccessError(error);
      if (signal.aborted) return;
      if (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 408) {
        setRefusal(problem(error));
      } else {
        setOutcome({ receipt: expected, status: "unknown" });
      }
    } finally {
      finish(signal);
    }
  }

  if (!operator || operator.signal.aborted) return null;
  const blocker = !target.available ? "Power controls require an active node."
    : recordedForBoot ? recordedBlocker
    : waitingForBoot ? "A power request for this boot was sent. Check the node before issuing another command."
    : !report?.powerAvailable || !bootId
      ? powerBlockers.get(report?.powerBlocker ?? "") ?? "Power controls are unavailable for this node."
    : undefined;

  return <Section title="Hardware and power" action={
    <Button ref={refresh} variant="outline" aria-disabled={!!busy} onClick={() => void load()}>
      {snapshot || readError || busy || outcome || refusal ? "Refresh hardware" : "Load hardware"}
    </Button>
  }>
    <div className="grid gap-3">
      {busy === "read" && !report && <Loading />}
      {busy === "power" && <p role="status">Sending power request…</p>}
      {readError && <ViewError error={readError.error} />}
      {!report && !readError && !busy && <p className="text-muted-foreground">Load a snapshot to see hardware and power availability.</p>}
      {report && <>
        {report.hardware && target.available && !outcome && <label className="flex items-center gap-2">
          <input type="checkbox" checked={live} onChange={event => setLiveTarget(event.target.checked ? target : undefined)} />
          Refresh every 5 seconds
        </label>}
        {report.hardware ? <HardwareDetails hardware={report.hardware} /> : <p className="text-muted-foreground">Hardware telemetry is unavailable for this node.</p>}
        <div className="grid gap-3 rounded-sm border p-3 [overflow-wrap:anywhere]">
          <Details entries={[
            ["Boot ID", bootId ? <code>{bootId}</code> : "Unreported"],
          ]} />
          {last
            ? <Details entries={[["Last power operation", <>{enumLabel(last.action)} · <code>{last.operationId}</code></>],
              ["Operation boot ID", <code>{last.bootId}</code>]]} />
            : <p className="text-muted-foreground">No power operation reported.</p>}
          {blocker && <p className="text-muted-foreground">{blocker}</p>}
          <div className="flex flex-wrap gap-2">
            {actions.map(action => <Button key={action} variant="danger-outline" disabled={!canPower} onClick={event => {
              if (!canPower || !snapshot) return;
              trigger.current = event.currentTarget;
              setConfirmation({ action, snapshot });
            }}>{enumLabel(action)}</Button>)}
          </div>
        </div>
      </>}
      {refusal && <p role="alert">{refusal} Refresh hardware before issuing a new request.</p>}
      {outcome && <p role={outcome.status === "unknown" ? "alert" : "status"} className="[overflow-wrap:anywhere]">
        {outcome.status === "unknown"
          ? "Power request outcome is unknown. The node may already be going offline. Refresh hardware to check its boot ID and last power operation."
          : outcome.status === "recorded"
            ? `${enumLabel(outcome.receipt.action)} request recorded by the node. Check the node’s power state.`
            : `${enumLabel(outcome.receipt.action)} request accepted. The node may go offline.`}
        {" Operation ID "}<code>{outcome.receipt.operationId}</code>.
      </p>}
    </div>
    <Dialog open={!!confirmation} onOpenChange={open => { if (!open) setConfirmation(undefined); }}>
      <DialogContent onCloseAutoFocus={event => {
        event.preventDefault();
        const button = trigger.current;
        if (button?.isConnected && !button.disabled) button.focus();
        else refresh.current?.focus();
      }}>
        <DialogHeader>
          <DialogTitle>Confirm {confirmation?.action}</DialogTitle>
          <DialogDescription>
            {confirmation && <>
              {enumLabel(confirmation.action)} <strong>{confirmation.snapshot.target.name}</strong> (node ID <code>{confirmation.snapshot.target.id}</code>).
              This will take the node offline and may interrupt workloads and services.
              {confirmation.action === "shutdown" && " You may need physical access to turn it back on."}
            </>}
          </DialogDescription>
        </DialogHeader>
        {!canConfirm && <p role="status">The node state changed. Close this dialog and refresh hardware before requesting power.</p>}
        <DialogFooter>
          <DialogClose asChild><Button variant="outline">Cancel</Button></DialogClose>
          <Button variant="destructive" disabled={!canConfirm} onClick={() => void requestPower()}>Confirm {confirmation?.action}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </Section>;
}
