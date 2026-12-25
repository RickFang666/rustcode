import type { Command, Workspace } from "./runtime";

interface BenchmarkResult {
  name: string;
  p50: number;
  p99: number;
}

const SAMPLE_COUNT = 120;

/** Measure a workload with the same percentile calculation used in the report. */
export async function measure<T>(
  label: string,
  workload: () => Promise<T>,
): Promise<BenchmarkResult> {
  const samples: number[] = [];

  for (let i = 0; i < SAMPLE_COUNT; i++) {
    const started = performance.now();
    await workload();
    samples.push(performance.now() - started);
  }

  samples.sort((a, b) => a - b);
  const percentile = (ratio: number) =>
    samples[Math.floor(samples.length * ratio)] ?? 0;

  return { name: label, p50: percentile(0.5), p99: percentile(0.99) };
}

export async function runCommand(workspace: Workspace, command: Command) {
  return measure(command.id, async () => {
    const source = await workspace.read(command.file);
    await workspace.applyEdit(source, command.edit);
    console.log(`${command.id}: ${source.length} bytes`);
  });
}
