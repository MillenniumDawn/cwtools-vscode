/* --------------------------------------------------------------------------------------------
 * Copyright (c) Microsoft Corporation. All rights reserved.
 * Licensed under the MIT License. See License.txt in the project root for license information.
 * ------------------------------------------------------------------------------------------ */

import * as path from "path";
import * as vscode from "vscode";
import type { ExtensionContext, WorkspaceFolder } from "vscode";
import { workspace, window, commands, l10n } from "vscode";
import type { LanguageClient } from "vscode-languageclient/node";

import { isOtherGamesMod, serverExe as resolveServerExe } from "./engine";
import { detectGameAndVanilla } from "./detectGame";
import type { GameDetection } from "./detectGame";
import { resolveRulesCache } from "./rulesSetup";
import { prepareClientStart } from "./startupPreparation";
import {
	createLanguageClient,
	observeRulesFileNotifications,
	observeWatchedFileEvents,
} from "./lspClient";
import { registerServerNotifications, type InitialScanOutcome } from "./serverNotifications";
import { registerDocumentLanguage } from "./documentLanguage";
import { gameContentRoots } from "./gameContentRoots";
import { registerCommands } from "./commands";
import { registerPackedFiles } from "./packedFiles";
import { registerNotStartedReport, registerSetupReport } from "./setupReport";
import { setTrustedRoots } from "./trustedPaths";
import { initializeLogger, logInfo, logError, errorMessage } from "./logger";
import { showServerBlockedDialog } from "./serverBlockedDialog";
import type * as GraphPanelModule from "./graphPanel";

let defaultClient: LanguageClient;
// The rules-sync host suite needs the managed cache root without guessing globalStorage's path.
let rulesCacheRoot: string | undefined;
// The status item's text getter, once registerServerNotifications has run.
let statusText: (() => string | undefined) | undefined;
let notifyStopped: (() => void) | undefined;

// What activate() hands back to other extensions and to the host tests. The
// tests can't import graphPanel.ts directly: the extension host runs the
// esbuild bundle, so a direct import would give them a second copy of the
// module with its own GraphPanel.currentPanel, and the panel they inspect
// would never be the one the extension opened.
export interface CwtoolsApi {
	graphPanel(): Promise<typeof GraphPanelModule>;
	/** Classify a workspace through the bundled detector, also used by host tests. */
	detectGameAndVanilla(root: WorkspaceFolder): Promise<GameDetection>;
	/** Commands the running server advertised, empty if it never started. */
	serverCommands(): readonly string[];
	/** The running client's output, without exposing the client itself. */
	serverOutputChannel():
		| Pick<vscode.LogOutputChannel, "appendLine" | "info">
		| undefined;
	/** The rules cache root dir, once activation has resolved it. */
	rulesCacheRoot(): string | undefined;
	/** The status bar item's current text, once activation has created it. */
	serverStatusText(): string | undefined;
	/** PID of the child owned by this client, for lifecycle diagnostics. */
	serverProcessId(): number | undefined;
	/** Observe watched-file events for one URI forwarded to LSP in host tests. */
	observeServerWatchedFileEvents(uri: string): {
		count: () => number;
		dispose: () => void;
	};
	/** Observe outgoing external-rules notifications for host tests. */
	observeRulesFileNotifications(): ReturnType<typeof observeRulesFileNotifications>;
	/** This module's deactivate(), which no VS Code API lets a test call. */
	deactivate(): Thenable<void> | undefined;
}

export async function activate(context: ExtensionContext): Promise<CwtoolsApi> {
	const api: CwtoolsApi = {
		graphPanel: () => import("./graphPanel"),
		detectGameAndVanilla,
		serverCommands: () =>
			defaultClient?.initializeResult?.capabilities.executeCommandProvider
				?.commands ?? [],
		serverOutputChannel: () => defaultClient?.outputChannel,
		rulesCacheRoot: () => rulesCacheRoot,
		serverStatusText: () => statusText?.(),
		serverProcessId: () => defaultClient?.serverProcess?.pid,
		observeServerWatchedFileEvents: observeWatchedFileEvents,
		observeRulesFileNotifications,
		deactivate,
	};
	if (
		workspace.getConfiguration("cwtools").get<boolean>("enable", true) === false
	) {
		registerNotStartedReport(context, "the cwtools.enable setting is false");
		return api;
	}
	// The first workspace folder containing a root descriptor is the one CWTools
	// serves, unless the launcher keeps it with another game's mods. Keep this
	// selection together with the gate: otherwise a descriptor in a later folder
	// could authorize the unrelated first folder, which the language client and
	// game detection would then select independently.
	let selectedRoot: WorkspaceFolder | undefined;
	for (const folder of workspace.workspaceFolders ?? []) {
		try {
			const stat = await workspace.fs.stat(
				vscode.Uri.joinPath(folder.uri, "descriptor.mod"),
			);
			if (
				(stat.type & vscode.FileType.File) !== 0 &&
				!isOtherGamesMod(folder.uri.fsPath)
			) {
				selectedRoot = folder;
				break;
			}
		} catch {
			// This folder does not contain a descriptor; try the next root.
		}
	}
	void commands.executeCommand(
		"setContext",
		"cwtoolsEnabled",
		selectedRoot !== undefined,
	);
	if (!selectedRoot) {
		registerNotStartedReport(
			context,
			"no workspace folder has a descriptor.mod file of a supported game at its root",
		);
		return api;
	}
	const root = selectedRoot;
	// The editor/title graph button is gated on `cwtoolsWebview == false`, which an
	// unset key does not satisfy. Only GraphPanel ever wrote this key, so without a
	// seed the button could not appear until a panel had opened and closed once.
	void commands.executeCommand("setContext", "cwtoolsWebview", false);

	const outputChannel = window.createOutputChannel("CWTools", { log: true });
	context.subscriptions.push(outputChannel);
	initializeLogger(outputChannel);

	// Writable, per-extension cache dir. globalStorage survives extension
	// updates and is writable everywhere; the install dir (extensionPath) is
	// wiped on every update and can be read-only.
	const cacheDir = path.join(context.globalStorageUri.fsPath, ".cwtools");
	rulesCacheRoot = cacheDir;

	const init = async function (
		language: string,
		workspaceFolder: WorkspaceFolder,
		detectedBy: GameDetection["source"],
	) {
		// Include `.` in the word pattern so a dotted event/decision id
		// (`namespace.1`) selects whole on double-click and resolves via
		// go-to-definition, instead of splitting at the dot. (#39)
		const langConfigDisposable = vscode.languages.setLanguageConfiguration(
			"paradox",
			{ wordPattern: /"?([^\s]+)"?/ },
		);
		context.subscriptions.push(langConfigDisposable);

		// The Rust language server, bundled per-platform. Resolve the binary for
		// this platform or bail with a clear message.
		const serverExe = resolveServerExe(context);
		registerSetupReport(context, () => defaultClient, {
			language,
			detectedBy,
			serverExe,
			cacheDir,
			workspaceFolder,
		});
		if (!serverExe) {
			// Not awaited: an error notification stays up until it is dismissed, so
			// awaiting it parks activation forever wherever nobody can click it,
			// which is exactly the headless extension host the tests run in.
			void window.showErrorMessage(
				l10n.t(
					"CWTools: no language server binary found. Re-install the extension or build the server.",
				),
			);
			return;
		}
		logInfo(`Using server: ${serverExe}`);

		const resolveRules = () =>
			resolveRulesCache(language, cacheDir, workspaceFolder.uri.fsPath);
		const { rulesCache, fetchUpstream, deferInitialScan } =
			await prepareClientStart(serverExe, resolveRules);

		// Where a location the server reports is allowed to point. Anything else
		// needs the user to confirm before it opens (see trustedPaths.ts).
		const trustedRulesRoots = (rulesPath: string) =>
			setTrustedRoots([
				cacheDir,
				rulesPath,
				workspace.getConfiguration("cwtools").get<string>(`cache.${language}`),
			]);
		trustedRulesRoots(rulesCache);
		// No notifications yet, so nothing may authorize a rules reload.
		let initialScanDone: () => Promise<InitialScanOutcome> = () =>
			Promise.resolve({ kind: "stopped", isCurrent: () => false });

		// registerServerNotifications (below) owns markStopped, but the
		// errorHandler that calls it has to be in clientOptions before the
		// client exists, so this holder lets the client be created first.
		const { client, syncRules } = createLanguageClient(
			context,
			{
				language,
				serverExe,
				cacheDir,
				rulesCache,
				resolveRulesCache: resolveRules,
				onRulesCacheChanged: trustedRulesRoots,
				deferInitialScan,
				initialScanDone: () => initialScanDone(),
				workspaceFolder,
			},
			() => notifyStopped?.(),
		);
		defaultClient = client;
		client.registerProposedFeatures();
		registerPackedFiles(context);

		const readContentRoots = () => {
			const settings = workspace.getConfiguration("cwtools");
			return gameContentRoots(
				workspaceFolder.uri.fsPath,
				settings.get<string[]>("parentMods"),
				settings.get<string>(`cache.${language}`),
			);
		};
		const tracker = await registerDocumentLanguage(
			context,
			client,
			"paradox",
			readContentRoots,
		);
		const notifications = registerServerNotifications(context, client, tracker.updateServerContentRoots);
		initialScanDone = notifications.initialScanDone;
		statusText = notifications.statusText;
		notifyStopped = notifications.markStopped;

		registerCommands(
			context,
			client,
			tracker,
			serverExe,
			language,
			notifications.initialScanDone,
			workspaceFolder,
		);
		// Activation returns before this point when CWTools is disabled, has no
		// descriptor, or has no server binary. The palette hides the client-owned
		// commands until they exist, so they cannot dead-end in "command not found".
		void commands.executeCommand("setContext", "cwtoolsCommandsRegistered", true);

		// Subscriptions are pushed here so the client is disposed with the extension.
		context.subscriptions.push(client);
		try {
			await client.start();
			// Classify the already-focused editor now that getFileTypes can be
			// answered. Not awaited: activation shouldn't wait on a server round-trip.
			void tracker.classifyActiveEditor();
			// Clone/pull the rules repo without blocking activation; the server
			// reloads its rules once the fetch lands (see rulesSetup.ts).
			if (fetchUpstream) syncRules();
		} catch (err) {
			const msg = errorMessage(err);
			logError("client.start() error", err);
			if (showServerBlockedDialog(err, serverExe)) {
				return;
			}
			window.showErrorMessage(
				l10n.t("CWTools language server failed to start: {0}", msg),
			);
			return;
		}
	};

	const { languageId, source } = await detectGameAndVanilla(root);

	await init(languageId, root, source);

	return api;
}

// VS Code awaits a thenable returned from deactivate(), but it does not await
// the disposal of context.subscriptions, so returning stop() here is what lets
// the LSP shutdown/exit handshake finish and the server exit on its own rather
// than dying with the extension host. (#502)
export function deactivate(): Thenable<void> | undefined {
	notifyStopped?.();
	// stop() throws unless the client is Running, same as restart()'s stop half.
	return defaultClient?.isRunning() ? defaultClient.stop() : undefined;
}
