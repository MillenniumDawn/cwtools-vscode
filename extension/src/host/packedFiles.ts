import { commands, workspace } from "vscode";
import type { ExtensionContext } from "vscode";
import { serverCommand } from "../common/serverCommandContract";

/** Files inside the DLC archives of the base game, which only the server can read. */
export const PACKED_SCHEME = "cwtools-dlc";

export function registerPackedFiles(context: ExtensionContext): void {
	context.subscriptions.push(
		workspace.registerTextDocumentContentProvider(PACKED_SCHEME, {
			provideTextDocumentContent: (uri) =>
				commands.executeCommand<string | null>(
					serverCommand("getPackedText"),
					uri.toString(),
				),
		}),
	);
}
