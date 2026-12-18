import { serverCommand } from "../common/serverCommandContract";

// The graph is built from the server's `getGraphData` command. Reading the
// capability instead of hardcoding the answer keeps the commands hidden while
// the server is unavailable and lights them back up when it advertises them.
export const GRAPH_DATA_COMMAND = serverCommand("getGraphData");

export function graphDataAvailable(serverCommands: readonly string[] | undefined): boolean {
	return serverCommands?.includes(GRAPH_DATA_COMMAND) ?? false;
}

export const GRAPH_ENTITY_AT_POSITION_COMMAND = serverCommand("getGraphEntityAtPosition");

export function graphEntityAtPositionAvailable(
	serverCommands: readonly string[] | undefined,
): boolean {
	return serverCommands?.includes(GRAPH_ENTITY_AT_POSITION_COMMAND) ?? false;
}

// The workspace-wide auto-fix runs the server's `fixAllWorkspace` command. The
// pinned engine doesn't advertise it, so the palette entry is hidden rather than
// dead-ending in a protocol error; a newer server lights it back up.
export const FIX_ALL_WORKSPACE_COMMAND = serverCommand("fixAllWorkspace");

export function fixAllWorkspaceAvailable(serverCommands: readonly string[] | undefined): boolean {
	return serverCommands?.includes(FIX_ALL_WORKSPACE_COMMAND) ?? false;
}

export const FORMAT_WORKSPACE_COMMAND = serverCommand("formatWorkspace");

export function formatWorkspaceAvailable(serverCommands: readonly string[] | undefined): boolean {
	return serverCommands?.includes(FORMAT_WORKSPACE_COMMAND) ?? false;
}

export const VALIDATE_WORKSPACE_COMMAND = serverCommand("validateWorkspace");

export function validateWorkspaceAvailable(serverCommands: readonly string[] | undefined): boolean {
	return serverCommands?.includes(VALIDATE_WORKSPACE_COMMAND) ?? false;
}
