// Timings taken inside the extension host, added to the exported profiling
// report. No vscode import, so the node unit tests load it as is.

export type FileListOutcome = "created" | "refreshed" | "unchanged";

export interface FileListTiming {
	readonly files: number;
	readonly outcome: FileListOutcome;
	readonly ms: number;
}

/** Keeps the newest `capacity` records and drops the oldest first. */
export class HostTimings {
	private readonly records: FileListTiming[] = [];

	constructor(private readonly capacity = 200) {}

	record(timing: FileListTiming): void {
		if (this.records.length >= this.capacity) {
			this.records.shift();
		}
		this.records.push(timing);
	}

	snapshot(): readonly FileListTiming[] {
		return [...this.records];
	}
}

export const hostTimings = new HostTimings();

/** The server log with the host section appended, or the log as is when there are no host records. */
export function profilingReport(
	serverLog: string,
	timings: readonly FileListTiming[],
): string {
	if (timings.length === 0) {
		return serverLog;
	}
	const section = [
		"=== Extension-host timings (TypeScript host, not the Rust server) ===",
		"updateFileList: milliseconds from the notification handler starting to the file tree create or refresh call returning. It is not UI paint, and the content-root update counts only until its first await.",
		"outcome=unchanged means the file list signature matched and the tree was not rebuilt. Records are oldest first.",
		...timings.map(
			(t) =>
				`updateFileList outcome=${t.outcome} files=${t.files} ms=${t.ms.toFixed(3)}`,
		),
		"",
	].join("\n");
	if (serverLog.length === 0) {
		return section;
	}
	return `${serverLog}${serverLog.endsWith("\n") ? "" : "\n"}\n${section}`;
}
