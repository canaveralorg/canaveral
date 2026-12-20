#!/bin/sh
set -eu
cd "$(dirname "$0")"

revision=6926ea7990abf2fbc3f549680b6d9e42c4b1426d
source_sha=e4dfb8e3fdb7b1a967d71081b9cb5478eb15835bcc4dc1a95be25afd82ffa9b1
cache=${LEASE_CACHE_DIR:-.cache}
jar="$cache/tlc-$revision.jar"
workers=${LEASE_WORKERS:-2}
heap=${LEASE_HEAP_GB:-1}
case "$workers" in 1|2|3|4|5|6) ;; *) exit 2 ;; esac
case "$heap" in 1|2|3|4|5|6|7|8) ;; *) exit 2 ;; esac

verify_source() {
    if command -v sha256sum >/dev/null 2>&1; then
        printf '%s  %s\n' "$source_sha" "$1" | sha256sum -c -
    else
        printf '%s  %s\n' "$source_sha" "$1" | shasum -a 256 -c -
    fi
}

build_tlc() (
    if ! command -v ant >/dev/null 2>&1; then
        printf 'Apache Ant is required to build TLC on a cache miss.\n' >&2
        return 1
    fi
    # Stage in the cache directory so the final rename is atomic.
    build=$(mktemp -d "$cache/.build.XXXXXXXX")
    trap 'rm -rf "$build"' 0
    trap 'exit 1' HUP INT TERM
    archive="$build/tlaplus.tar.gz"
    curl -q --fail --silent --show-error --location --retry 2 -o "$archive" \
        "https://codeload.github.com/tlaplus/tlaplus/tar.gz/$revision"
    verify_source "$archive"
    tar -xf "$archive" -C "$build"
    tools="$build/tlaplus-$revision/tlatools/org.lamport.tlatools"
    started=$(date +%s)
    printf 'Building TLC from upstream commit %s\n' "$revision"
    # Upstream's dist target packages some test support classes.
    ant -noinput -nouserlib -noclasspath -f "$tools/customBuild.xml" \
        -Dgit.revision="$revision" -Dgit.shortRevision="$(printf '%.7s' "$revision")" \
        compile compile-test dist
    mv "$tools/dist/tla2tools.jar" "$jar"
    printf 'Built TLC in %s s\n' "$(( $(date +%s) - started ))"
)

prepare() {
    mkdir -p "$cache" .runs
    run=$(mktemp -d .runs/check.XXXXXXXX)
    trap 'rm -rf "$run"' 0
    trap 'exit 1' HUP INT TERM
    if [ -f "$jar" ]; then
        printf 'Using cached TLC for %s\n' "$revision"
    else
        build_tlc
    fi
}

# Each configuration's specification and checked properties are pinned, so
# dropping one from a .cfg fails here even when TLC still completes.
declared() {
    awk '$1 == "SPECIFICATION" { print "spec:" $2 }
         $1 ~ /^INVARIANTS?$/ { for (i = 2; i <= NF; i++) print "inv:" $i }
         $1 ~ /^PROPERT(Y|IES)$/ { for (i = 2; i <= NF; i++) print "prop:" $i }' "$1.cfg" |
        LC_ALL=C sort | tr '\n' ' ' | sed 's/ $//'
}

pinned() {
    while read -r cfg properties; do
        if [ "$cfg" = "$1" ]; then printf '%s\n' "$properties"; return 0; fi
    done <<'DECLARATIONS'
AdapterAdmission inv:Exclusion inv:FenceReplies inv:IndependentProgress spec:Spec
AdjacentApplyBase inv:Inv spec:Base
AdjacentApplyInduction inv:Inv spec:Induction
AdjacentApplyRun inv:Inv spec:Run
AdjacentApplyThreeBase inv:Inv spec:Base
AdjacentApplyThreeInduction inv:Inv spec:Induction
AdjacentApplyThreeRun inv:Inv spec:Run
BoundRealistic inv:SafeRelease spec:Spec
BoundWide inv:SafeRelease spec:Spec
CommittedClockCapFive inv:AtMostOnce inv:NeverAhead inv:PerInterval prop:Monotonic spec:CapFiveSpec
CommittedClockFractional inv:AtMostOnce inv:NeverAhead prop:Monotonic spec:Spec
CommittedClockInterval inv:AtMostOnce inv:NeverAhead inv:PerInterval prop:Monotonic spec:Spec
CommittedClockThree inv:AtMostOnce inv:NeverAhead prop:Monotonic spec:Spec
CommittedClockTwo inv:AtMostOnce inv:NeverAhead prop:Monotonic spec:Spec
DecisionRefinement inv:Guarantee inv:Inv prop:Persistence prop:Simulation spec:Spec
DelayedGrant inv:Guarantee inv:OwnTermGrant spec:Spec
DelayedSurrender inv:Guarantee inv:SingleRecovery spec:Spec
DeposedHeartbeat inv:Guarantee inv:OwnTermGrant spec:Spec
EarlyMajority inv:Guarantee spec:Spec
EpochAdmission inv:Guarantee spec:Spec
ExceptionTwo inv:NoDuplicatePhysical spec:Spec
FalseList inv:Guarantee spec:Spec
FollowerStorage inv:Guarantee spec:Spec
FreshContactProgress prop:Progress spec:Liveness
FreshContactSafety inv:ExactMatch inv:FreshBound spec:Safety
GrantRace inv:Agreement inv:Guarantee inv:LocalPins inv:OwnTermGrant inv:ProjectionInvariant spec:Spec
GrantRaceSafety inv:Guarantee spec:Spec
HigherTermOnly inv:Guarantee spec:Spec
InheritedGrant inv:Agreement inv:Guarantee inv:LocalPins inv:OwnTermGrant inv:ProjectionInvariant spec:Spec
InheritedMinority inv:Guarantee spec:Spec
JointAbort inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
JointBlocking inv:Guarantee spec:Spec
JointBlockingProjection inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
JointLeaderLoss inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
JointRecovery inv:Guarantee inv:SingleRecovery spec:Spec
JointLease inv:CutoffRetention inv:ExactFinal inv:ExactLoss inv:Guarantee inv:NoJointRecovery inv:OriginalDeadline inv:PinsExact inv:SealDrained inv:SealRetention inv:TimedAdmission spec:Spec
JointLeaseActivation inv:ActivationGuarantee spec:ActivationSpec
JointLeaseSafety inv:Guarantee spec:Spec
JointLeaseSigning inv:Guarantee spec:Spec
JointTiming inv:Guarantee spec:Spec
KernelBase inv:Guarantee inv:Inv spec:Base
KernelInduction inv:Guarantee inv:Inv spec:Induction
KernelPairBase inv:Guarantee inv:Inv spec:Base
KernelPairInduction inv:Guarantee inv:Inv spec:Induction
KernelRun inv:Guarantee inv:Inv spec:Run
KernelSafety inv:Guarantee spec:Run
LeaderStorage inv:Guarantee spec:Spec
LossCommit inv:ExactCommit inv:ExactCredits inv:Guarantee inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:Spec
LossCommitInherited inv:ExactCommit inv:ExactCredits inv:Guarantee inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:Spec
LossCommitOverwrite inv:ExactCommit inv:ExactCredits inv:Guarantee inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:Spec
LossCommitRenewed inv:ExactCommit inv:ExactCredits inv:Guarantee inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:Spec
LossComposition inv:ExactCommit inv:ExactMatch inv:MajorityAfterDrain inv:PinsExact inv:RecordedAfterDrain inv:ReplacementAfterDrain spec:Spec
LossCompositionCompletion spec:Spec
LossCutoff inv:ClosedLossRetainsAuthority inv:NoDuplicate inv:PlacementRequiresProof spec:Spec
LossCutoffDuplicate inv:NoDuplicate spec:Spec
LossCutoffProof inv:PlacementRequiresProof spec:Spec
LossDrain inv:Guarantee spec:Spec
LossDrainTurnover inv:Guarantee spec:Spec
LossDrainTurnoverWake inv:Guarantee spec:Spec
LossDrainWake inv:Guarantee spec:Spec
LossPhases inv:Assigned inv:ExactCommit inv:ExactCredits inv:Guarantee inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:PhasedSpec
LossReplay inv:Assigned inv:Deferral inv:ExactCommit inv:ExactCredits inv:FreshRequiresContact inv:FullWait inv:GrantRecovered inv:GrantRequestExact inv:Guarantee inv:OriginalDeadline inv:PinsExact inv:PrefixAgreement inv:RecordsExact inv:SampleBound spec:ReplaySpec
LossReplaySafety inv:ExactCommit inv:Guarantee spec:ReplaySpec
LossTurnover inv:Assigned inv:ExactCommit inv:ExactCredits inv:FreshRequiresContact inv:GrantRequestExact inv:Guarantee inv:InstallationWait inv:LocalCutoffWait inv:OriginalDeadline inv:PinsExact inv:PrefixAgreement inv:RecordsExact spec:TurnoverSpec
LossSample inv:Bound inv:Eligible inv:Stopped spec:Spec
LossSampleStop inv:Stopped spec:Spec
MaintenanceFreeze inv:ClearanceStable inv:SafePlannedShutdown spec:Spec
MaintenanceFreezeSafety spec:Spec
MaintenanceInstall inv:Guarantee inv:LeaseUnchanged inv:SafePlannedShutdown spec:Spec
MaintenanceRaftTiming inv:ExactInstallation inv:Guarantee inv:SafePlannedShutdown spec:Spec
MaintenanceWire inv:ActivationAcknowledged inv:ExactInstallation inv:Guarantee inv:LeaseUnchanged inv:SafePlannedShutdown spec:Spec
MaintenanceWireSafety spec:Spec
MajorityDrain inv:Guarantee spec:Spec
MajoritySilence inv:Guarantee spec:Spec
MembershipTurnover inv:FinalEvidence inv:Guarantee inv:JointEvidence inv:JointStorage inv:LocalWait inv:SealDrain inv:SealPersistence spec:Spec
MembershipTurnoverSafety inv:Guarantee spec:Spec
MinorityCommit inv:Guarantee spec:Spec
MixedAuthority inv:Guarantee spec:Spec
OrdinaryRenewal inv:Certified inv:Deadline spec:Spec
OverwrittenMinority inv:Guarantee prop:ProjectionStep spec:Spec
PinBase inv:Inv prop:Retention spec:Base
PinInduction inv:Inv prop:Retention spec:Induction
PrefixMatchBase inv:Inv spec:Base
PrefixMatchInduction inv:Inv spec:Induction
PrefixMatchRun inv:Inv spec:Run
PromiseTimingBase inv:Guarantee inv:Inv spec:Base
PromiseTimingInduction inv:Guarantee inv:Inv spec:Induction
PromiseTimingRun inv:Guarantee inv:Inv spec:Spec
PromiseTimingSafety inv:Guarantee spec:Spec
RaftProjection inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant spec:Spec
RaftProjectionFree inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
RaftProjectionPair inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
RaftProjectionPairSix inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
RaftSmallFree inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
RebootedMinority inv:Guarantee spec:Spec
RecoveryCrash inv:Guarantee inv:SingleRecovery spec:Spec
RecoveryCrashSafety inv:Guarantee spec:Spec
RecoveryContest inv:NoPrematureSeed inv:RecoveryRemainsPossible inv:SingleExecution inv:SingleRecovery inv:SurrenderFences spec:Spec
RecoveryContestSafety inv:NoPrematureSeed inv:SingleExecution inv:SingleRecovery inv:SurrenderFences spec:Spec
RecoveryFrontierMembership inv:JointWitness inv:SingleExecution spec:Spec
RecoveryFrontierPair inv:AcknowledgedWriteSurvives inv:SingleExecution prop:RecoveryCompletes spec:Spec
RecoveryJointBase inv:Guarantee inv:Inv inv:SingleRecovery spec:Base
RecoveryJointInduction inv:Guarantee inv:Inv inv:SingleRecovery spec:Induction
RecoveryJointRun inv:Guarantee inv:Inv inv:SingleRecovery spec:Run
RecoveryLogOrder inv:AcknowledgedWriteSurvives spec:Spec
RecoveryLogOrderLaterTerm inv:AcknowledgedWriteSurvives spec:Spec
RecoveryPairBase inv:Guarantee inv:Inv inv:SingleRecovery spec:Base
RecoveryPairInduction inv:Guarantee inv:Inv inv:SingleRecovery spec:Induction
RecoveryProofBase inv:Guarantee inv:Inv inv:SingleRecovery spec:Base
RecoveryProofInduction inv:Guarantee inv:Inv inv:SingleRecovery spec:Induction
RecoveryProofRun inv:Guarantee inv:Inv inv:SingleRecovery spec:Run
RecoveryProofSafety inv:Guarantee spec:Run
RecoverySingle inv:SingleRecovery spec:Run
RecoverySingleFence inv:Guarantee inv:NoCutCandidate inv:SingleRecovery spec:Base
RecoveryWeakCut inv:Guarantee inv:SingleRecovery spec:Run
RepeatedCarry inv:Guarantee spec:Spec
RepeatedCarrySoak inv:Guarantee spec:Spec
RetryLaterIndex inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
ReturnVoter inv:Guarantee inv:SingleRecovery spec:Spec
SameTickGrant inv:Agreement inv:Guarantee inv:LocalPins inv:OwnTermGrant inv:ProjectionInvariant spec:Spec
StaleGrant inv:Agreement inv:Guarantee inv:LocalPins inv:OwnTermGrant inv:ProjectionInvariant spec:Spec
StoreRefinement inv:Inv prop:Simulation spec:Spec
TargetPin inv:Guarantee spec:Spec
ThreeBlocking inv:Guarantee spec:Spec
TimingReal4 inv:ClockEnvelope inv:Guarantee spec:Spec
TimingReal4Base inv:Guarantee inv:Inv inv:TimingPermit spec:Base
TimingReal4Induction inv:Guarantee inv:Inv inv:TimingPermit spec:Induction
TimingWide4 inv:ClockEnvelope inv:Guarantee spec:Spec
TimingWide4Base inv:Guarantee inv:Inv inv:TimingPermit spec:Base
TimingWide4Induction inv:Guarantee inv:Inv inv:TimingPermit spec:Induction
TwoSplit inv:Guarantee inv:SingleRecovery spec:Spec
TwoVoterPromises inv:BindingPolicy inv:DeadlineSound inv:NoDuplicate inv:NoLossWithHold inv:NoRevival inv:PinProgress inv:PromiseBacked inv:SplitProgress spec:Spec
TwoVoterPromisesSafety inv:DeadlineSound inv:NoDuplicate inv:NoLossWithHold inv:NoRevival inv:PromiseBacked spec:Spec
UnsealedFinal inv:Agreement inv:Guarantee inv:LocalPins inv:ProjectionInvariant prop:ProjectionStep spec:Spec
DECLARATIONS
    return 1
}

check() (
    name=$1
    module=$2
    mutation=$3
    expected=$4
    extra=${5:-}
    case "${suite:-one}" in
        positive) [ "$mutation" = none ] && [ "$expected" = pass ] || return 0 ;;
        mutations) [ "$mutation" != none ] || return 0 ;;
        witnesses) [ "$mutation" = none ] && [ "$expected" != pass ] || return 0 ;;
    esac
    if [ ! -f "$name.cfg" ] || [ ! -f "$module.tla" ]; then
        printf 'Missing TLC configuration or module: %s.cfg / %s.tla\n' "$name" "$module" >&2
        return 1
    fi
    actual=$(declared "$name")
    if ! expected_properties=$(pinned "$name") || [ "$actual" != "$expected_properties" ]; then
        printf 'Configuration %s.cfg declares "%s", pinned "%s"\n' "$name" "$actual" \
            "${expected_properties:-}" >&2
        return 1
    fi
    if [ "$mutation" != none ] && ! grep -q '^Mutation = ' "$name.cfg"; then
        printf 'Configuration %s.cfg has no rewritable Mutation constant\n' "$name" >&2
        return 1
    fi
    if [ "${inventory:-false}" = true ]; then
        printf 'lease-model::%s/%s/%s/%s%s\n' "$mode" "$name" "$mutation" "$expected" "${extra:+/$extra}"
        return 0
    fi
    cfg="$run/$name.cfg"
    log="$run/$name.log"
    rm -rf "$run/states"
    sed "s/^Mutation = .*/Mutation = \"$mutation\"/" "$name.cfg" > "$cfg"
    if [ -n "$extra" ]; then
        printf 'INVARIANT %s\n' "$extra" >> "$cfg"
    fi

    printf '\n%s (mutation=%s, expected=%s)\n' "$name" "$mutation" "$expected"
    status=0
    set --
    if [ "${LEASE_CONTINUE:-0}" = 1 ]; then set -- -continue; fi
    java -Djava.io.tmpdir="$run" "-Xmx${heap}g" -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers "$workers" \
        -metadir "$run/states" -config "$cfg" -noGenerateSpecTE "$@" "$module" \
        > "$log" 2>&1 || status=$?
    if [ "$expected" = pass ] && [ "$status" -eq 0 ] &&
        grep -q 'Model checking completed. No error has been found.' "$log"; then
        grep -E 'states generated|Finished in' "$log" | tail -n 2
    elif { [ "$status" -eq 12 ] || [ "$status" -eq 13 ] ||
           { [ "$status" -eq 0 ] && [ "${LEASE_CONTINUE:-0}" = 1 ]; }; } &&
        grep -Eq "((Invariant|Action property) $expected is violated(\.| by the initial state:)|Temporal property $expected was violated\.)" "$log" &&
        ! grep -q "TLC threw an unexpected exception" "$log"; then
        grep -E 'is violated|was violated|states generated|Finished in' "$log"
        if grep -q 'violated by the initial state:' "$log"; then
            printf 'Trace states: 1\n'
        else
            printf 'Trace states: %s\n' "$(grep -c '^State [0-9]' "$log")"
        fi
        if [ "${LEASE_TRACE:-0}" = 1 ]; then cat "$log"; fi
    else
        cat "$log" >&2
        printf 'Unexpected TLC result (exit %s)\n' "$status" >&2
        return 1
    fi
)

proofs() {
    check CommittedClockTwo CommittedClock none pass
    check CommittedClockThree CommittedClock none pass
    check CommittedClockInterval CommittedClock none pass
    check CommittedClockFractional CommittedClock none pass
    for mutation in reuse-baseline early-baseline undiscounted bare-applies charge-wake; do
        check CommittedClockTwo CommittedClock "$mutation" NeverAhead
    done
    check CommittedClockTwo CommittedClock skip-expected AtMostOnce
    check CommittedClockInterval CommittedClock one-cap-margin PerInterval
    check CommittedClockFractional CommittedClock round-up NeverAhead
    for mutation in no-barrier barrier-before-inherited straddle; do
        check CommittedClockThree CommittedClock "$mutation" pass
    done
    check CommittedClockThree CommittedClock none NoInheritedThenFresh NoInheritedThenFresh
    check CommittedClockTwo CommittedClock none NoLostThenFresh NoLostThenFresh
    check CommittedClockThree CommittedClock none NoCap NoCap
    check CommittedClockCapFive CommittedClock none NoTightMargin NoTightMargin
    for mutation in send-undurable stale-store; do
        check PrefixMatchRun PrefixMatch "$mutation" Inv
    done
    check AdjacentApplyRun AdjacentApply unbound-learn Inv
    for mode_name in Base Induction Run; do
        check "AdjacentApplyThree${mode_name}" AdjacentApply none pass
    done
    for cfg in LossCommit LossCommitInherited LossCommitOverwrite LossCommitRenewed; do
        check "$cfg" LossCommit none pass
    done
    for mutation in skip-install-wait ignore-grant-cutoff omit-stop-tail omit-wake-error; do
        check LossCommit LossCommit "$mutation" Guarantee
    done
    check LossCommit LossCommit duplicate-receipt ExactCommit
    for mutation in stale-receipt index-only-receipt keep-credits; do
        check LossCommitOverwrite LossCommit "$mutation" ExactCredits
    done
    for mutation in forget-overwrite volatile-pin retire-on-learn retire-by-target; do
        check LossCommitOverwrite LossCommit "$mutation" PinsExact
    done
    check LossCommitOverwrite LossCommit record-conflict RecordsExact
    for target in NoDelayedRenewal NoWakeInTail NoDrainedRenewedCommit; do
        check LossCommit LossCommit none "$target" "$target"
    done
    for target in NoInheritedCommit NoInheritedApply; do
        check LossCommitInherited LossCommit none "$target" "$target"
    done
    for target in NoOldReceipt NoIndexAlias NoDoublePin NoConflictWithRetry NoRetryRecord; do
        check LossCommitOverwrite LossCommit none "$target" "$target"
    done
    check LossCommitRenewed LossCommit none NoRenewedTurnover NoRenewedTurnover
    check LossCutoff LossCutoff none pass
    check LossCutoff LossCutoff renew-after-loss NoDuplicate
    check LossCutoffDuplicate LossCutoff use-inert-loss NoDuplicate
    for mutation in skip-loss skip-revocation skip-gate; do
        check LossCutoffDuplicate LossCutoff "$mutation" NoDuplicate
    done
    # These are policy mutants. Their replacements can still be physically exclusive.
    for mutation in default-enabled skip-profile allow-voter allow-learner local-enable; do
        check LossCutoffProof LossCutoff "$mutation" PlacementRequiresProof
    done
    check LossCutoff LossCutoff local-disable ClosedLossRetainsAuthority
    check LossCutoff LossCutoff none NoReplacement NoReplacement
    check LossCutoff LossCutoff none NoReplacementUnderSecondLeader NoReplacementUnderSecondLeader
    check LossPhases LossPhases none pass
    for mutation in unapplied-predecessor reuse-intent; do
        check LossPhases LossPhases "$mutation" Assigned
    done
    for target in NoDeferredIntent NoConfirmedRetry; do
        check LossPhases LossPhases none "$target" "$target"
    done
    check LossTurnover LossTurnover none pass
    check LossTurnover LossTurnover stale-sign FreshRequiresContact
    check LossTurnover LossTurnover accept-stale-grant GrantRequestExact
    check LossTurnover LossTurnover receipt-deadline OriginalDeadline
    check LossTurnover LossTurnover skip-install-wait InstallationWait
    check LossTurnover LossTurnover ignore-grant-cutoff LocalCutoffWait
    check LossTurnover LossTurnover confirm-before-apply Assigned
    for target in NoInstallationBoundTurnover NoCutoffBoundTurnover; do
        check LossTurnover LossTurnover none "$target" "$target"
    done
    for mutation in promise-ignores-pins skip-install; do
        check LossCompositionCompletion LossComposition "$mutation" MajorityAfterDrain MajorityAfterDrain
        check LossCompositionCompletion LossComposition "$mutation" ReplacementAfterDrain ReplacementAfterDrain
    done
    for mutation in omit-tail old-cutoff ignore-reservation; do
        check LossCompositionCompletion LossComposition "$mutation" ReplacementAfterDrain ReplacementAfterDrain
    done
    check LossCompositionCompletion LossComposition minority-commit CompletedExactCommit CompletedExactCommit
    for mutation in volatile-pin drop-overwritten-pin snapshot-drops-history; do
        check LossCompositionCompletion LossComposition "$mutation" CompletedPinsExact CompletedPinsExact
    done
    for target in NoCrashRetry NoSnapshotRetry NoInheritedLoss NoDeferredLoss \
            NoPinnedPromise NoChainedPromise NoDeposedGrant; do
        check LossCompositionCompletion LossComposition none "$target" "$target"
    done
    check LossReplay LossReplay none pass
    for mutation in lose-sample lose-pending torn-row; do
        check LossReplay LossReplay "$mutation" GrantRecovered
    done
    check LossReplaySafety LossReplay lose-pending Guarantee
    check LossReplay LossReplay first-cutoff FullWait
    check LossReplay LossReplay count-catchup FullWait
    check LossReplaySafety LossReplay count-catchup Guarantee
    check LossReplay LossReplay reuse-sample SampleBound
    check LossReplay LossReplay reuse-slot SampleBound
    check LossReplay LossReplay keep-anchor FullWait
    check LossReplay LossReplay short-receipt ExactCredits
    check LossReplaySafety LossReplay short-receipt ExactCommit
    for mutation in volatile-pin forget-overwrite; do
        check LossReplay LossReplay "$mutation" PinsExact
    done
    check LossReplay LossReplay record-conflict RecordsExact
    for mutation in unapplied-predecessor reuse-intent; do
        check LossReplay LossReplay "$mutation" Assigned
    done
    for target in NoCrashBeforeRetry NoCrashAfterRetry NoRecoveredInheritance NoLiveRecovery; do
        check LossReplay LossReplay none "$target" "$target"
    done
    check MembershipTurnover MembershipTurnover none pass
    for mutation in old-only new-only; do
        check MembershipTurnover MembershipTurnover "$mutation" JointEvidence
    done
    check MembershipTurnover MembershipTurnover wrong-cut FinalEvidence
    check MembershipTurnover MembershipTurnover wrong-epoch FinalEvidence
    check MembershipTurnover MembershipTurnover forget-seal SealPersistence
    for mutation in early-seal promise-after-seal; do
        check MembershipTurnover MembershipTurnover "$mutation" SealDrain
    done
    for mutation in skip-install skip-cutoff; do
        check MembershipTurnover MembershipTurnover "$mutation" LocalWait
    done
    for mutation in no-seal short-reserve no-wait ignore-reserve new-only-loss; do
        check MembershipTurnoverSafety MembershipTurnover "$mutation" Guarantee
    done
    for target in NoLiveChange NoDelayedReply NoBlockedCarry NoJointDeferral; do
        check MembershipTurnover MembershipTurnover none "$target" "$target"
    done
    check LossSample LossSample none pass
    for mutation in first-run partial-inventory skip-install old-cutoff revision; do
        check LossSampleStop LossSample "$mutation" Stopped
    done
    for mutation in origin continuity term predecessor \
            skip-proposal-role changed-operation changed-term displaced-intent; do
        check LossSample LossSample "$mutation" Bound
    done
    check LossSample LossSample skip-role Eligible
    for target in NoFreshRetry NoRefusal; do
        check LossSample LossSample none "$target" "$target"
    done
    check LossDrainWake LossDrain none pass
    check LossDrainTurnoverWake LossDrain none pass
    for mutation in host-stamp follower-sign; do
        check LossDrain LossDrain "$mutation" Guarantee
    done
    for mutation in late-predecessor propose-before-apply no-barrier; do
        check LossDrain LossDrain "$mutation" pass
    done
    check LossDrainTurnover LossDrain none NoImmediateInheritedLoss NoImmediateInheritedLoss
    check LossDrainTurnover LossDrain rewait-inherited pass NoImmediateInheritedLoss
    for name in MaintenanceInstall MaintenanceRaftTiming; do
        for mutation in missing-shutdown-ack expired-shutdown-ack; do
            check "$name" "$name" "$mutation" SafePlannedShutdown
        done
    done
    check MaintenanceRaftTiming MaintenanceRaftTiming none NoPlannedShutdown NoPlannedShutdown
    check MixedAuthority RepeatedCarry none pass
    for mutation in renew-clears-maintenance omit-maintenance-check activation-crosses-loss; do
        check MixedAuthority RepeatedCarry "$mutation" Guarantee
    done
    for target in NoMixedAuthority NoMixedLoss; do
        check MixedAuthority RepeatedCarry none "$target" "$target"
    done
    check FreshContactSafety FreshContact none pass
    check FreshContactProgress FreshContact none pass
    for mutation in receipt-clock replay-contact reuse-round; do
        check FreshContactSafety FreshContact "$mutation" FreshBound
    done
    for mutation in probe-acks-loss stale-retry; do
        check FreshContactSafety FreshContact "$mutation" ExactMatch
    done
    for mutation in serialize-probe ignore-fresh; do
        check FreshContactProgress FreshContact "$mutation" Progress
    done
    for target in NoPrefixWhileDeferred NoContactExpires NoHealedRetry; do
        check FreshContactSafety FreshContact none "$target" "$target"
    done
    for mode_name in Base Induction Run; do
        check "AdjacentApply${mode_name}" AdjacentApply none pass
        check "PrefixMatch${mode_name}" PrefixMatch none pass
    done
    for mutation in forget-overwrite index-commit release-neighbor revoke-conflict; do
        check AdjacentApplyRun AdjacentApply "$mutation" Inv
    done
    for mutation in stale-match unbound-checkpoint index-match; do
        check PrefixMatchRun PrefixMatch "$mutation" Inv
    done
    for target in NoRetainedOverwrite NoConflictApplied NoAdjacentRetry; do
        check AdjacentApplyRun AdjacentApply none "$target" "$target"
    done
    check PrefixMatchRun PrefixMatch none NoDelayedMatch NoDelayedMatch
    check RepeatedCarry RepeatedCarry none pass
    for mutation in unscaled pin-on-commit commit-unmatched volatile-reservation; do
        check RepeatedCarry RepeatedCarry "$mutation" Guarantee
    done
    check RepeatedCarry RepeatedCarry none NoRepeatedCarryLoss NoRepeatedCarryLoss
    check MaintenanceRaftTiming MaintenanceRaftTiming none pass
    for mutation in forget-inherited-hold unscaled-maintenance; do
        check MaintenanceRaftTiming MaintenanceRaftTiming "$mutation" Guarantee
    done
    check MaintenanceRaftTiming MaintenanceRaftTiming replay-ack ExactInstallation
    for target in NoInheritedActivation NoReplayedOffer; do
        check MaintenanceRaftTiming MaintenanceRaftTiming none "$target" "$target"
    done
    check MaintenanceWire MaintenanceWire none pass
    while read -r mutation invariant; do
        check MaintenanceWireSafety MaintenanceWire "$mutation" "$invariant" "$invariant"
    done <<'MUTATIONS'
partial-ack ActivationAcknowledged
any-offer-ack ActivationAcknowledged
install-on-prepare LeaseUnchanged
install-any-prepared ExactInstallation
forget-follower-hold Guarantee
restart-forgets-hold Guarantee
skip-barrier Guarantee
install-time-anchor Guarantee
missing-confirmation SafePlannedShutdown
unaged-confirmation SafePlannedShutdown
uncharged-delay SafePlannedShutdown
unbounded-delay SafePlannedShutdown
MUTATIONS
    for target in NoInheritedActivation NoReplacedActivation NoSplitInstall NoPlannedShutdown \
            NoPlannedAfterHandover NoLossAfterMaintenance NoRestartedHoldLoss; do
        check MaintenanceWire MaintenanceWire none "$target" "$target"
    done
    check MaintenanceFreeze MaintenanceFreeze none pass
    while read -r mutation; do
        check MaintenanceFreezeSafety MaintenanceFreeze "$mutation" SafePlannedShutdown SafePlannedShutdown
    done <<'MUTATIONS'
no-freeze
uncommitted-freeze
volatile-freeze
append-time-only
ignore-pending-release
release-while-cleared
MUTATIONS
    for target in NoPlannedShutdown NoShutdownAfterHandover NoShutdownAfterRestart NoRefusedRace \
            NoAdmissionAheadOfFreeze NoAdmissionAfterRelease; do
        check MaintenanceFreeze MaintenanceFreeze none "$target" "$target"
    done
    check LossDrain LossDrain none pass
    check LossDrainTurnover LossDrain none pass
    for mutation in ignore-grant-cutoff skip-install-wait equal-rates omit-stop-tail \
        omit-wake-error reuse-clock-origin stale-sign; do
        check LossDrain LossDrain "$mutation" Guarantee
    done
    for target in NoTurnoverRace NoInheritedLoss; do
        check LossDrainTurnover LossDrain none "$target" "$target"
    done
    for target in NoRenewalTail NoGrantAfterCutoff; do
        check LossDrain LossDrain none "$target" "$target"
    done
    check MaintenanceInstall MaintenanceInstall none pass
    check MaintenanceInstall MaintenanceInstall commit-arms LeaseUnchanged
    check MaintenanceInstall MaintenanceInstall partial-ack LeaseUnchanged
    check MaintenanceInstall MaintenanceInstall ignore-tail Guarantee
    for target in NoCrashBeforeCommit NoCrashBeforeAck NoMaintenanceOutage NoMaintenanceTail; do
        check MaintenanceInstall MaintenanceInstall none "$target" "$target"
    done
    check OrdinaryRenewal OrdinaryRenewal none pass
    check OrdinaryRenewal OrdinaryRenewal receipt-clock Deadline
    check OrdinaryRenewal OrdinaryRenewal ignore-effective Certified
    check OrdinaryRenewal OrdinaryRenewal sign-inherited Certified
    for target in NoDelayed NoReorder NoInherited NoTermRetry NoCommittedBeforeReplyCrash \
        NoJointInFlight NoLearnerAfterRestart NoOverwrittenAfterRestart; do
        check OrdinaryRenewal OrdinaryRenewal none "$target" "$target"
    done
    for name in KernelBase KernelInduction KernelRun KernelPairBase KernelPairInduction; do
        check "$name" ReservationKernel none pass
    done
    check KernelRun ReservationKernel none NoPendingMembership NoPendingMembership
    check StoreRefinement StoreRefinement none pass
    check DecisionRefinement DecisionRefinement none pass
    check DecisionRefinement DecisionRefinement wrong-key-apply Persistence
    check AdapterAdmission AdapterAdmission none pass
    check AdapterAdmission AdapterAdmission serialize-probe IndependentProgress
    check AdapterAdmission AdapterAdmission write-held Exclusion
    check AdapterAdmission AdapterAdmission vote FenceReplies
    check AdapterAdmission AdapterAdmission covered-snapshot FenceReplies
    check AdapterAdmission AdapterAdmission none NoOtherProgress NoOtherProgress
    check EpochAdmission EpochAdmission none pass
    check EpochAdmission EpochAdmission none NoPromoted NoPromoted
    for mutation in ignore-epoch absent-as-current ignore-incarnation ignore-generation skip-revocations; do
        check EpochAdmission EpochAdmission "$mutation" Guarantee
    done
    check JointTiming JointTiming none pass
    check JointTiming JointTiming unscaled Guarantee
    check JointTiming JointTiming only-old Guarantee
    check JointTiming JointTiming one-short pass
    for mutation in reserve-over-pin timed-pin store-over-reserve unsealed insufficient-blockers \
        no-seal early-append expire-support old-only untagged carry-starts; do
        check KernelInduction ReservationKernel "$mutation" Inv
        check KernelSafety ReservationKernel "$mutation" Guarantee
    done

    for name in PinBase PinInduction; do
        check "$name" PinProof none pass
    done
    for mutation in volatile-pin forget-on-overwrite; do
        check PinInduction PinProof "$mutation" Retention
    done
    for mutation in reserve-over-pin store-over-reserve; do
        check PinInduction PinProof "$mutation" Inv
    done

    for name in RecoveryProofBase RecoveryProofInduction RecoveryProofRun RecoveryPairBase RecoveryPairInduction \
        RecoveryJointBase RecoveryJointInduction RecoveryJointRun; do
        check "$name" RecoveryProof none pass
    done
    check RecoveryJointRun RecoveryProof none NoJointStart NoJointStart
    check RecoveryWeakCut RecoveryProof none pass
    check RecoverySingleFence RecoveryProof none pass
    check RecoveryWeakCut RecoveryProof ignore-cut Guarantee
    for mutation in repeat-surrender forget-surrender missing-reply skip-recovery-wait joint-recovery false-list; do
        check RecoveryProofSafety RecoveryProof "$mutation" Guarantee
    done
    for mutation in missing-reply repeat-surrender forget-surrender; do
        check RecoverySingle RecoveryProof "$mutation" SingleRecovery
    done
    for name in PromiseTimingBase PromiseTimingInduction PromiseTimingRun; do
        check "$name" PromiseTiming none pass
    done
    check PromiseTimingSafety PromiseTiming unscaled-promise Guarantee
    check PromiseTimingSafety PromiseTiming one-short pass
    check PromiseTimingRun PromiseTiming none NoRelease NoRelease

    for name in TimingWide4 TimingReal4; do
        check "$name" HostTiming none pass TimingPermit
        check "${name}Base" HostTiming none pass
        check "${name}Induction" HostTiming none pass
        for mutation in short-wait no-latency late-watch unsafe-wake; do
            check "$name" HostTiming "$mutation" Guarantee
        done
    done
    for mutation in no-step sleep-stalls-watch resume-expired; do
        check TimingWide4 HostTiming "$mutation" Guarantee
    done
    for mutation in short-wait no-latency late-watch unsafe-wake no-step sleep-stalls-watch resume-expired; do
        check TimingWide4Induction HostTiming "$mutation" Inv
    done
    for name in BoundWide BoundRealistic; do
        check "$name" TimingBound none pass
        check "$name" TimingBound one-unit-short SafeRelease
    done
}

regressions() {
    for name in RaftProjection GrantRace InheritedGrant RebootedMinority LeaderStorage FollowerStorage \
        MinorityCommit DeposedHeartbeat DelayedGrant SameTickGrant; do
        check "$name" RaftLease none pass
    done
    check InheritedMinority RaftLease none NoInherited NoInherited
    check InheritedGrant RaftLease none NoReplaced NoReplaced
    check InheritedGrant RaftLease sign-inherited OwnTermGrant
    check DeposedHeartbeat RaftLease none NoDeposedAttempt NoDeposedAttempt
    check GrantRace RaftLease none NoRenewal NoRenewal
    check StaleGrant RaftLease none pass NoIsolatedGrant
    check StaleGrant RaftLease stale-sign NoIsolatedGrant NoIsolatedGrant
    check StaleGrant RaftLease stale-sign pass
    check SameTickGrant RaftLease none NoIsolatedGrant NoIsolatedGrant
    check SameTickGrant RaftLease none NoRenewal NoRenewal
    check SameTickGrant RaftLease none NoReplaced NoReplaced
    check RaftSmallFree RaftLease none pass
    check HigherTermOnly RaftLease none NoTermRiseWithoutVote NoTermRiseWithoutVote
    check RaftProjectionPair RaftLease none NoSecondLeader NoSecondLeader
    check RaftProjectionPairSix RaftLease none NoFollowerLossStore NoFollowerLossStore
    check OverwrittenMinority RaftLease none pass
    check JointAbort RaftLease none pass
    check JointAbort RaftLease none NoJointAbort NoJointAbort
    check JointBlocking RaftLease none pass
    check JointBlocking RaftLease joint-old-only Guarantee
    for name in JointBlockingProjection RetryLaterIndex UnsealedFinal JointLeaderLoss; do
        check "$name" RaftLease none pass
    done
    check RetryLaterIndex RaftLease none NoRetryAfterAbort NoRetryAfterAbort
    check UnsealedFinal RaftLease none NoUnsealedFinalAttempt NoUnsealedFinalAttempt
    check JointLeaderLoss RaftLease none NoReplaced NoReplaced
    check TargetPin RaftLease none NoUnrelatedCarry NoUnrelatedCarry
    check TargetPin RaftLease global-pin pass NoUnrelatedCarry
    check TargetPin RaftLease none NoTargetStopped NoTargetStopped
    check ThreeBlocking RaftLease none pass
    check ThreeBlocking RaftLease single-promise Guarantee
    check MajoritySilence RaftLease none pass NoMajorityPromise
    check MajoritySilence RaftLease promise-with-majority NoMajorityPromise NoMajorityPromise
    check MajorityDrain RaftLease none NoReplaced NoReplaced
    check MajorityDrain RaftLease none pass NoRefreshedStall
    check MajorityDrain RaftLease promise-with-majority NoRefreshedStall NoRefreshedStall
    while read -r name mutation; do
        check "$name" RaftLease "$mutation" Guarantee
    done <<'MUTATIONS'
InheritedMinority timed-pin
EarlyMajority legacy-gates
RebootedMinority volatile-pin
LeaderStorage leader-over-promise
FollowerStorage follower-over-promise
MinorityCommit commit-minority
GrantRaceSafety ignore-grant-cutoff
DeposedHeartbeat stale-append
DelayedGrant receipt-clock
MUTATIONS
    for name in ReturnVoter RecoveryCrash DelayedSurrender TwoSplit JointRecovery; do
        check "$name" RecoveryEpoch none pass
    done
    check ReturnVoter RecoveryEpoch none NoReturnedVoter NoReturnedVoter
    check RecoveryCrash RecoveryEpoch none NoRecoveredSnapshot NoRecoveredSnapshot
    check DelayedSurrender RecoveryEpoch none NoRecoveredSnapshot NoRecoveredSnapshot
    check TwoSplit RecoveryEpoch none NoContinuedSplit NoContinuedSplit
    check RecoveryCrashSafety RecoveryEpoch missing-reply Guarantee
    check RecoveryCrash RecoveryEpoch missing-reply SingleRecovery
    check FalseList RecoveryEpoch false-list Guarantee
    check ExceptionTwo RecoveryEpoch false-list NoDuplicatePhysical
    check JointRecovery RecoveryEpoch joint-recovery Guarantee
    check RecoveryLogOrder RecoveryLogOrder none pass
    check RecoveryLogOrder RecoveryLogOrder term-then-index AcknowledgedWriteSurvives
    check RecoveryLogOrderLaterTerm RecoveryLogOrder none pass
    check RecoveryLogOrderLaterTerm RecoveryLogOrder index-only AcknowledgedWriteSurvives
    check RecoveryFrontierPair RecoveryFrontier none pass
    check RecoveryFrontierPair RecoveryFrontier highest-applied AcknowledgedWriteSurvives
    check RecoveryFrontierPair RecoveryFrontier refuse-ambiguity RecoveryCompletes
    check RecoveryFrontierPair RecoveryFrontier none NoPairSeed NoPairSeed
    check RecoveryFrontierMembership RecoveryFrontier none pass
    check RecoveryFrontierMembership RecoveryFrontier ignore-membership SingleExecution
    check RecoveryFrontierMembership RecoveryFrontier none NoFrozenJoint NoFrozenJoint
    check RecoveryContest RecoveryContest none pass
    check RecoveryContest RecoveryContest none NoContestWinner NoContestWinner
    for mutation in convert-without-self-proof convert-both-directions; do
        check RecoveryContest RecoveryContest "$mutation" RecoveryRemainsPossible
        check RecoveryContestSafety RecoveryContest "$mutation" pass
    done
    check RecoveryContest RecoveryContest convert-after-receipt pass
    check RecoveryContestSafety RecoveryContest missing-receipt SingleRecovery
    check RecoveryContestSafety RecoveryContest forget-pledge SingleRecovery
    check RecoveryContest RecoveryContest skip-drain NoPrematureSeed
    check RecoveryContest RecoveryContest duplicate-start SingleExecution
    check TimingWide4 HostTiming none NoAwakeReplacement NoAwakeReplacement
}

two_voter_promises() {
    check TwoVoterPromises TwoVoterPromises none pass
    for mutation in wrong-target wrong-incarnation wrong-execution wrong-installation wrong-epoch \
            wrong-activation old-boot old-challenge wrong-send; do
        check TwoVoterPromises TwoVoterPromises "$mutation" BindingPolicy
    done
    for mutation in reply-before-durable receipt-clock wrong-send wrong-target wrong-incarnation \
            wrong-execution wrong-installation wrong-epoch wrong-activation; do
        check TwoVoterPromisesSafety TwoVoterPromises "$mutation" PromiseBacked
    done
    for mutation in old-boot old-challenge; do
        check TwoVoterPromisesSafety TwoVoterPromises "$mutation" pass
    done
    check TwoVoterPromises TwoVoterPromises late-stop DeadlineSound
    check TwoVoterPromises TwoVoterPromises revive-stopped NoRevival
    for mutation in loss-over-hold promise-over-pin forget-hold no-rebase commit-with-one-pin \
            commit-without-pins peer-hold-skip volatile-pin; do
        check TwoVoterPromises TwoVoterPromises "$mutation" NoLossWithHold
    done
    for mutation in skip-original-drain replace-before-loss; do
        check TwoVoterPromises TwoVoterPromises "$mutation" NoDuplicate
    done
    check TwoVoterPromises TwoVoterPromises global-pin PinProgress
    check TwoVoterPromisesSafety TwoVoterPromises global-pin pass
    for mutation in accept-expired reserve-without-clock reserve-with-fresh-contact \
            reserve-after-loss rebase-retry commit-during-split; do
        check TwoVoterPromises TwoVoterPromises "$mutation" pass
    done
    for witness in NoBothContinue NoPinnedStops NoSinglePinStops NoLostReplyRetry NoReorderedReply \
            NoLateReply NoVoterRetry NoDurableRetryAfterCrash NoReplyAcrossHostRestart \
            NoReservedReplyAcrossHostRestart NoReplyAfterHostClockBreak NoDrainThenReplace \
            NoClockDrainThenReplace NoPeerHoldDrain NoSharedVoterPin NoRestartedPinCommit; do
        check TwoVoterPromises TwoVoterPromises none "$witness" "$witness"
    done
}

run_suite() (
    suite=$1
    proofs
    regressions
    two_voter_promises
)

joint_signing() {
    check JointLeaseSigning JointLease none pass SignatureSafe
    for mutation in old-only-sign new-only-sign wrong-term-ack other-round-ack other-cut-ack \
            ignore-observed-loss early-round aged-round sign-inherited; do
        check JointLeaseSigning JointLease "$mutation" SignatureSafe SignatureSafe
    done
    check JointLeaseSigning JointLease contact-as-grant-proof Guarantee
    check JointLeaseSigning JointLease relax-signing pass
    for witness in NoOldOnlyIssuer NoNewOnlyIssuer; do
        check JointLeaseSigning JointLease none "$witness" "$witness"
    done
}

joint_composition() {
    check JointLeaseActivation JointLease none pass
    for mutation in list-only-seal ignore-unscoped-hold; do
        check JointLeaseActivation JointLease "$mutation" ActivationGuarantee
    done
    for witness in NoRecreatedPromise NoRecreatedCut; do
        check JointLeaseActivation JointLease none "$witness" "$witness"
    done
    check JointLease JointLease none pass
    while read -r mutation invariant; do
        check JointLeaseSafety JointLease "$mutation" "$invariant" "$invariant"
    done <<'MUTATIONS'
receipt-deadline OriginalDeadline
no-seal Guarantee
wrong-cut-seal Guarantee
wrong-epoch-seal ExactFinal
reuse-cut-proof ExactFinal
seal-before-drain Guarantee
promise-after-seal Guarantee
unseal-on-abandon Guarantee
drop-snapshot-seal Guarantee
drop-snapshot-pin PinsExact
drop-snapshot-cutoff CutoffRetention
drop-overwritten-pin PinsExact
ignore-pin Guarantee
restart-drops-hold Guarantee
skip-install TimedAdmission
skip-cutoff Guarantee
old-only-loss Guarantee
new-only-loss Guarantee
ignore-reservation Guarantee
rebind-loss ExactLoss
allow-joint-recovery NoJointRecovery
MUTATIONS
    for witness in NoJointRenewal NoDelayedAcrossCut NoResumedFinal NoLiveFinal \
            NoHistoricalSnapshot NoConflictResolution NoInheritedLoss NoFreshSuccessorLoss \
            NoPostFinalLoss NoOldOnlyWhileJoint NoNewOnlyWhileJoint NoRemovedLeader NoRestartHold; do
        check JointLease JointLease none "$witness" "$witness"
    done
}

dispatch() {
    mode=$1
    case "$mode" in
        fast) dispatch proofs; dispatch loss-composition; dispatch joint-composition; dispatch joint-signing; dispatch mutations; dispatch witnesses ;;
        full) dispatch proofs; dispatch loss-composition; dispatch joint-composition; dispatch joint-signing; dispatch projection ;;
        proofs) run_suite positive ;;
        loss-composition) check LossComposition LossComposition none pass ;;
        joint-composition) joint_composition ;;
        joint-signing) joint_signing ;;
        projection)
            check RaftProjectionFree RaftLease none pass
            check RaftProjectionPair RaftLease none pass
            check RaftProjectionPairSix RaftLease none pass
            ;;
        mutations|witnesses) run_suite "$mode" ;;
        soak) check RepeatedCarrySoak RepeatedCarry none pass ;;
        one) shift; check "$@" ;;
    esac
}

inventory=false
case "${1:-fast}" in
    tlc-revision) printf '%s\n' "$revision" ;;
    inventory)
        inventory=true
        dispatch proofs
        dispatch loss-composition
        dispatch joint-composition
        dispatch joint-signing
        dispatch projection
        dispatch mutations
        dispatch witnesses
        ;;
    fast|full|proofs|loss-composition|joint-composition|joint-signing|projection|mutations|witnesses|soak)
        prepare
        dispatch "${1:-fast}"
        ;;
    one)
        [ "$#" -ge 5 ] && [ "$#" -le 6 ] || exit 2
        prepare
        dispatch "$@"
        ;;
    *) printf 'Usage: %s [fast|full|proofs|loss-composition|joint-composition|joint-signing|projection|mutations|witnesses|soak|inventory|tlc-revision|one NAME MODULE MUTATION EXPECTED [INVARIANT]]\n' "$0" >&2
       exit 2 ;;
esac
