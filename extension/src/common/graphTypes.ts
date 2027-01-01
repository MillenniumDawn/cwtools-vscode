/**
 * Types for the graph data returned by getGraphData command
 */

// Static, not `await import('vscode')`: esbuild bundles this file as CJS with
// vscode external, and it leaves a native dynamic import alone. That goes
// through Node's ESM resolver, which never sees the host's require('vscode')
// shim, so the call threw ERR_MODULE_NOT_FOUND in the packaged extension. The
// webview imports this module with `import type` only, so nothing browser-side
// pulls vscode in.
import { commands } from "vscode";
import { serverCommand } from "./serverCommandContract";

/**
 * Represents a location in a file
 */
export interface GraphLocation {
	/** File path with forward slashes */
	filename: string;
	/** Line number (1-based) */
	line: number;
	/** Column number (1-based) */
	column: number;
}

/**
 * Represents a reference between graph nodes
 */
export interface GraphReference {
	/** The key/id of the referenced node */
	key: string;
	/** Whether this is an outgoing reference */
	isOutgoing: boolean;
	/** Optional label for the reference */
	label?: string;
}

/**
 * Represents a node in the graph
 */
export interface GraphNode {
	/** Unique identifier for the node */
	id: string;
	/** Display name for the node */
	name?: string;
	/** List of references to other nodes */
	references: GraphReference[];
	/** Location of the node in a file */
	location?: GraphLocation;
	/** Additional details as key-value pairs */
	details?: GraphNodeDetail[];
	/** Whether this is a primary node */
	isPrimary: boolean;
	/** Type of the entity */
	entityType: string;
	/** Display name for the entity type */
	entityTypeDisplayName?: string;
	/** Abbreviation for the node */
	abbreviation?: string;
}

/**
 * Represents a detail entry for a graph node
 */
export interface GraphNodeDetail {
	/** Key for the detail */
	key: string;
	/** Values associated with the key */
	values: string[];
}

/**
 * Complete graph data returned by getGraphData
 */
export type GraphData = GraphNode[];

/** Return the panel banner for capped server graphs. */
export function graphTruncationNotice(data: GraphData): string | undefined {
	return data.some((node) => node.details?.some((detail) => detail.key === "truncated"))
		? "This graph was capped; some nodes or connections are omitted."
		: undefined;
}

/** Where a graph from the server starts. */
export type GraphStart =
	/** The definition of one name. */
	| { entityType: string; rootInstance: string }
	/** Every definition in a file, given as its URI and first type. */
	| { entityType: string; file: string };

/**
 * State the graph webview persists across window reloads via setState.
 * Only the request parameters are kept: the graph data itself is re-requested
 * from the server (or re-imported) when the panel is restored.
 */
export interface GraphPanelState {
	/** Where the graph's data came from. */
	source: "server" | "json";
	/** Name of the JSON export selected by the user, when applicable. */
	fileName?: string;
	/** Where a server graph starts. */
	start?: GraphStart;
	/** Connection depth the graph was requested at. */
	depth?: number;
}

/** How one webview layout run ended. */
export type GraphLayoutOutcome =
	| "completed"
	| "superseded"
	| "timeout"
	| "failed";

/**
 * One graph's elapsed time on the webview's own clock, from receiving the graph
 * to layout completion. The host never compares it with a host timestamp.
 */
export interface GraphLayoutTiming {
	readonly nodes: number;
	readonly edges: number;
	readonly outcome: GraphLayoutOutcome;
	readonly ms: number;
}

/**
 * Wrapper function for getGraphData command
 * @param start Where the graph starts
 * @param depth The depth of connections to include
 * @returns Promise with the graph data
 */
export async function getGraphData(
	start: GraphStart,
	depth: number,
): Promise<GraphData> {
	const result = await commands.executeCommand<unknown[]>(
		serverCommand("getGraphData"),
		start.entityType,
		depth,
		...("file" in start ? [null, start.file] : [start.rootInstance]),
	);
	return result as GraphData;
}
