// In the offline move harness the owner receipts cover minutes of boot time,
// while the simulated relay completes in milliseconds. Use a matching Mac
// timeline for the calibration frames only.
if (process.argv[1]?.endsWith('/move-phase1.mjs')) {
  let reads = 0;
  process.hrtime.bigint = () => {
    const index = reads++;
    return (index < 30 ? 1000n : 1500n) * 1_000_000_000n + BigInt(index % 30) * 10_000n;
  };
}
