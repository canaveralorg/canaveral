import { writeFileSync } from 'node:fs';
import { join } from 'node:path';

// In the offline move harness the owner receipts cover minutes of boot time,
// while the simulated relay completes in milliseconds. Use a matching Mac
// timeline for the calibration frames only.
if (process.argv[1]?.endsWith('/move-phase1.mjs')) {
  let reads = 0;
  process.hrtime.bigint = () => {
    const index = reads++;
    if (index === 39) writeFileSync(join(process.env.LIMA_HOME, 'source-clock-sampled'), '');
    const permit = process.env.LAB_TEST_MOVE_CASE === 'overlap' ? 1_104_004n : 1_104_020n;
    const millis = index < 30 ? 1_000_000n : index < 40 ? 1_104_001n : index < 50 ? permit : 1_500_000n;
    return millis * 1_000_000n + BigInt(index) * 10_000n;
  };
}
