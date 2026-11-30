// Timings held by the extension host, added to the exported profiling report.
// No vscode import, so the node unit tests load it as is.

import type {
	GraphLayoutOutcome,
	GraphLayoutTiming,
} from "../common/graphTypes";

export type FileListOutcome = "created" | "refreshed" | "unchanged";

export interface FileListTiming {
	readonly files: number;
	readonly outcome: FileListOutcome;
	readonly ms: number;
}

/** Keeps the newest `capacity` records and drops the oldest first. */
export class HostTimings<T = FileListTiming> {
	private readonly records: T[] = [];

	constructor(private readonly capacity = 200) {}

	record(timing: T): void {
		if (this.records.length >= this.capacity) {
			this.records.shift();
		}
		this.records.push(timing);
	}

	snapshot(): readonly T[] {
		return [...this.records];
	}
}

export const hostTimings = new HostTimings();
// Its own buffer, so graph records never push file-list records out.
export const webviewTimings = new HostTimings<GraphLayoutTiming>();

const GRAPH_LAYOUT_OUTCOMES: ReadonlySet<string> = new Set<GraphLayoutOutcome>([
	"completed",
	"superseded",
	"timeout",
	"failed",
]);

function isCount(value: unknown): value is number {
	return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

/**
 * The timing in a webview message, or undefined when any field is out of range.
 * Only the known fields are kept, and the outcome has to be one of the four
 * values because it is written into the export text.
 */
export function parseGraphLayoutTiming(
	message: unknown,
): GraphLayoutTiming | undefined {
	if (typeof message !== "object" || message === null) {
		return undefined;
	}
	const { nodes, edges, outcome, ms } = message as Record<string, unknown>;
	if (
		!isCount(nodes) ||
		!isCount(edges) ||
		typeof outcome !== "string" ||
		!GRAPH_LAYOUT_OUTCOMES.has(outcome) ||
		typeof ms !== "number" ||
		!Number.isFinite(ms) ||
		ms < 0
	) {
		return undefined;
	}
	return { nodes, edges, outcome: outcome as GraphLayoutOutcome, ms };
}

function fileListSection(timings: readonly FileListTiming[]): string {
	return [
		"=== Extension-host timings (TypeScript host, not the Rust server) ===",
		"updateFileList: milliseconds from the notification handler starting to the file tree create or refresh call returning. It is not UI paint, and the content-root update counts only until its first await.",
		"outcome=unchanged means the file list signature matched and the tree was not rebuilt. Records are oldest first.",
		...timings.map(
			(t) =>
				`updateFileList outcome=${t.outcome} files=${t.files} ms=${t.ms.toFixed(3)}`,
		),
		"",
	].join("\n");
}

function graphLayoutSection(timings: readonly GraphLayoutTiming[]): string {
	return [
		"=== Graph webview timings (webview clock, not the Rust server or the extension host) ===",
		"graphLayout: milliseconds from the webview receiving a graph to layout completion (ELK stopped, isolated nodes placed, view fitted), measured on the webview's own clock. It is not first paint.",
		"outcome=superseded means a newer graph or an import replaced it mid-layout, timeout means ELK had not stopped when the layout time limit passed, and failed means the layout threw. Records are oldest first.",
		...timings.map(
			(t) =>
				`graphLayout outcome=${t.outcome} nodes=${t.nodes} edges=${t.edges} ms=${t.ms.toFixed(3)}`,
		),
		"",
	].join("\n");
}

/** The server log with the host and webview sections appended, or the log as is when there are no records. */
export function profilingReport(
	serverLog: string,
	timings: readonly FileListTiming[],
	graphTimings: readonly GraphLayoutTiming[] = [],
): string {
	const sections: string[] = [];
	if (timings.length > 0) {
		sections.push(fileListSection(timings));
	}
	if (graphTimings.length > 0) {
		sections.push(graphLayoutSection(graphTimings));
	}
	if (sections.length === 0) {
		return serverLog;
	}
	const body = sections.join("\n");
	if (serverLog.length === 0) {
		return body;
	}
	return `${serverLog}${serverLog.endsWith("\n") ? "" : "\n"}\n${body}`;
}
