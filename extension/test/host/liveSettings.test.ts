import * as assert from "assert";
import * as fs from "fs/promises";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import {
	activate,
	SAMPLE_ROOT,
	serverOutputChannel,
	wait,
	waitForLanguageServer,
	waitUntil,
} from "../support/utils";

const settingsFile = path.join(
	SAMPLE_ROOT,
	"common/live_settings/cwtools_live_settings.txt",
);
const workspaceRulesFolder = ".cwtools-test-rules";
const hoverTimeoutMs = 30_000;
const localisationPosition = new vscode.Position(1, 9);
const ownerPosition = new vscode.Position(2, 2);

const rulesText = (...names: string[]) =>
	`types = { ${names.map((name) => `type[${name}] = { path = "common/${name}" }`).join(" ")} }\n`;

// VS Code drops edits made before a watch is live and signals no readiness, so
// rewrite the file until one gets through.
async function writeUntilDelivered(
	file: string,
	delivered: () => boolean,
): Promise<boolean> {
	let probes = 0;
	let lastProbe = 0;
	return waitUntil(async () => {
		if (delivered()) return true;
		if (Date.now() - lastProbe >= 2_000) {
			lastProbe = Date.now();
			await fs.writeFile(file, rulesText(`probe${probes++}`));
		}
		return false;
	}, 20_000);
}

async function hoverText(
	uri: vscode.Uri,
	position: vscode.Position,
): Promise<string> {
	const hovers = await vscode.commands.executeCommand<vscode.Hover[]>(
		"vscode.executeHoverProvider",
		uri,
		position,
	);
	return (hovers ?? [])
		.flatMap((hover) => hover.contents)
		.map((content) => (typeof content === "string" ? content : content.value))
		.join("\n");
}

async function waitForHover(
	uri: vscode.Uri,
	position: vscode.Position,
	predicate: (text: string) => boolean,
	message: string,
): Promise<string> {
	let lastText = "";
	// didChangeConfiguration triggers a full re-index, and coverage
	// instrumentation can push that work past 15 s on a cold CI runner. Keep
	// the hover assertion strict while allowing the same operation to finish.
	const matched = await waitUntil(async () => {
		lastText = await hoverText(uri, position);
		return predicate(lastText);
	}, hoverTimeoutMs);
	if (!matched) {
		throw new Error(`${message}: ${JSON.stringify(lastText)}`);
	}
	return lastText;
}

suite("Live settings", function () {
	this.timeout(75_000);

	let document: vscode.TextDocument;

	function cwtoolsConfig(): vscode.WorkspaceConfiguration {
		return vscode.workspace.getConfiguration("cwtools");
	}

	async function resetLiveSettings(): Promise<void> {
		const cfg = cwtoolsConfig();
		const target = vscode.ConfigurationTarget.Workspace;
		await cfg.update("localisation.languages", undefined, target);
		await cfg.update("localisation.hoverShowAllLanguages", undefined, target);
		await cfg.update("hover.debug", undefined, target);
		await cfg.update("hover.scopeDisplay", undefined, target);
	}

	async function updateLiveSetting(
		section: string,
		value: unknown,
	): Promise<void> {
		await cwtoolsConfig().update(
			section,
			value,
			vscode.ConfigurationTarget.Workspace,
		);
	}

	suiteSetup(async () => {
		const cfg = cwtoolsConfig();
		await activate();
		assert.notStrictEqual(
			cfg.get<string>("rules_folder"),
			workspaceRulesFolder,
			"workspace-supplied rules_folder should not be effective",
		);
		document = await vscode.workspace.openTextDocument(settingsFile);
		await vscode.window.showTextDocument(document);
		const ready = await waitForLanguageServer(document.uri);
		assert.ok(ready, "language server should be ready");
		// Start from a known baseline so the first polling assertion is not flaky.
		await resetLiveSettings();
		await waitForHover(
			document.uri,
			localisationPosition,
			(text) => text.length > 0,
			"initial hover should be available",
		);
	});

	suiteTeardown(async () => {
		await resetLiveSettings();
		await vscode.commands.executeCommand("workbench.action.closeAllEditors");
	});

	setup(async () => {
		await resetLiveSettings();
	});

	teardown(async () => {
		await resetLiveSettings();
	});

	test("updates localisation language in the running server", async () => {
		await updateLiveSetting("localisation.languages", ["English"]);
		await waitForHover(
			document.uri,
			localisationPosition,
			(text) =>
				text.includes("English setting") &&
				!text.includes("Paramètre français"),
			"English localisation should be the only hover text before the update",
		);

		await updateLiveSetting("localisation.languages", ["French"]);
		const text = await waitForHover(
			document.uri,
			localisationPosition,
			(text) =>
				text.includes("Paramètre français") &&
				!text.includes("English setting"),
			"French localisation should replace English without restarting the server",
		);
		assert.ok(text.includes("Paramètre français"));
	});

	test("updates all-language hovers in the running server", async () => {
		await updateLiveSetting("localisation.languages", ["French"]);
		await updateLiveSetting("localisation.hoverShowAllLanguages", false);
		await waitForHover(
			document.uri,
			localisationPosition,
			(text) =>
				text.includes("Paramètre français") &&
				!text.includes("English setting"),
			"only the selected localisation language should be visible before the update",
		);

		await updateLiveSetting("localisation.hoverShowAllLanguages", true);
		const text = await waitForHover(
			document.uri,
			localisationPosition,
			(text) =>
				text.includes("Paramètre français") && text.includes("English setting"),
			"all configured localisation languages should appear without restarting the server",
		);
		assert.ok(text.includes("English setting"));
	});

	test("updates debug hover output in the running server", async () => {
		await updateLiveSetting("hover.debug", false);
		await waitForHover(
			document.uri,
			localisationPosition,
			(text) => !text.includes("**Localisation key** —"),
			"debug classification should be hidden before the update",
		);

		await updateLiveSetting("hover.debug", true);
		const text = await waitForHover(
			document.uri,
			localisationPosition,
			(text) => text.includes("**Localisation key** —"),
			"debug classification should appear without restarting the server",
		);
		assert.ok(text.includes("**Localisation key** —"));
	});

	interface ExternalRules {
		root: string;
		file: string;
		loads: (types?: number) => string[];
		loadsFrom: (root: string, types?: number) => string[];
		sawEvent: (file: string) => boolean;
		notifications: () => Array<Array<{ uri: string; type: 1 | 2 | 3 }>>;
		sawWatcher: (root: string) => boolean;
	}

	// Points rules_folder at a temp folder outside the workspace and returns once
	// the watcher on it is live. Each reload logs one "Loaded rules from" line
	// carrying the type count, which is how the callers tell reloads apart.
	async function withExternalRules(
		run: (rules: ExternalRules) => Promise<void>,
	): Promise<void> {
		const cfg = cwtoolsConfig();
		assert.strictEqual(cfg.get<boolean>("rules.autoReload"), true);
		const previousFolder = cfg.get<string>("rules_folder");
		const previousTestFolder = process.env.CWTOOLS_TEST_RULES_FOLDER;
		const rulesRoot = await fs.mkdtemp(
			path.join(os.tmpdir(), "cwtools-rules-live-"),
		);
		const rulesFile = path.join(rulesRoot, "live.cwt");
		const output = await serverOutputChannel();
		const messages: string[] = [];
		const info = output.info;
		output.info = new Proxy(info, {
			apply(target, thisArg, args) {
				if (typeof args[0] === "string") messages.push(args[0]);
				Reflect.apply(target, thisArg, args);
			},
		});
		const matchingLoadsFrom = (root: string, types?: number) =>
			messages.filter(
				(message) =>
					message.includes(`Loaded rules from ${root}`) &&
					(types === undefined || message.includes(`(${types} types`)),
			);
		const matchingLoads = (types?: number) =>
			matchingLoadsFrom(rulesRoot, types);
		const watcherReadyMessage = `Watching rules in ${rulesRoot}`;
		const delivered = new Set<string>();
		const observer = vscode.workspace.createFileSystemWatcher(
			new vscode.RelativePattern(vscode.Uri.file(rulesRoot), "**/*.cwt"),
		);
		for (const event of [observer.onDidCreate, observer.onDidChange]) {
			event((uri) => delivered.add(uri.fsPath));
		}
		try {
			await fs.writeFile(rulesFile, rulesText("first"));
			process.env.CWTOOLS_TEST_RULES_FOLDER = rulesRoot;
			await cfg.update(
				"rules_folder",
				rulesRoot,
				vscode.ConfigurationTarget.Global,
			);
			assert.ok(
				await waitUntil(() => matchingLoads().length >= 1, 15_000),
				"a valid rules_folder change should load rules without restarting",
			);
			assert.ok(
				await waitUntil(() => messages.includes(watcherReadyMessage), 15_000),
				"the external rules watcher should be registered before the file edit",
			);
			assert.ok(
				await writeUntilDelivered(rulesFile, () => matchingLoads().length >= 2),
				"the external rules watcher should deliver an edit once it is live",
			);
			const api = await activate();
			assert.ok(api, "extension activation should expose the host-test API");
			const rulesNotifications = api.observeRulesFileNotifications();
			try {
				await run({
					root: rulesRoot,
					file: rulesFile,
					loads: matchingLoads,
					loadsFrom: matchingLoadsFrom,
					sawEvent: (file) => delivered.has(file),
					notifications: rulesNotifications.notifications,
					sawWatcher: (root) => messages.includes(`Watching rules in ${root}`),
				});
			} finally {
				rulesNotifications.dispose();
			}
		} finally {
			process.env.CWTOOLS_TEST_RULES_FOLDER = previousTestFolder;
			await cfg.update(
				"rules_folder",
				previousFolder,
				vscode.ConfigurationTarget.Global,
			);
			observer.dispose();
			await fs.rm(rulesRoot, { recursive: true, force: true });
			output.info = info;
		}
	}

	async function checkStaleLocalisation(initiallyOpen: boolean): Promise<void> {
		await withExternalRules(async ({ file, loads }) => {
			const count = loads().length;
			await fs.writeFile(file, `types = { type[safety_thing] = {
 path = "game/common/live_settings"
 localisation = {
  ## required
  name = "$"
  ## required
  desc = "$_desc"
 }
} }
safety_thing = { x = scalar }\n`);
			assert.ok(await waitUntil(() => loads().length > count));
			const locUri = vscode.Uri.file(path.join(SAMPLE_ROOT, "localisation/cwtools_live_settings_l_english.yml"));
			if (!initiallyOpen) assert.ok(!vscode.workspace.textDocuments.some((doc) => doc.uri.toString() === locUri.toString()));
			let loc = initiallyOpen ? await vscode.workspace.openTextDocument(locUri) : undefined;
			const originalLoc = await fs.readFile(locUri.fsPath, "utf8");
			const originalScript = document.getText();
			try {
				const setup = new vscode.WorkspaceEdit();
				setup.replace(document.uri, new vscode.Range(0, 0, document.lineCount, 0), "cwtools_live_setting = { x = yes }\n");
				assert.ok(await vscode.workspace.applyEdit(setup));
				const missingKey = () => vscode.languages.getDiagnostics(document.uri).find((diag) =>
					(typeof diag.code === "object" ? diag.code.value : diag.code) === "CW100" && diag.message.includes("cwtools_live_setting_desc"));
				assert.ok(await waitUntil(() => missingKey() !== undefined, 30_000));
				const requestAction = async () => {
					let actions: vscode.CodeAction[] | undefined;
					let action: vscode.CodeAction | undefined;
					assert.ok(await waitUntil(async () => {
						const diagnostic = missingKey();
						if (!diagnostic) return false;
						actions = await vscode.commands.executeCommand<vscode.CodeAction[]>(
							"vscode.executeCodeActionProvider", document.uri, diagnostic.range, vscode.CodeActionKind.QuickFix.value,
						);
						action = actions?.find((candidate) => candidate.command?.command === "cwtools.applyCodeAction");
						return action !== undefined;
					}), `versioned localisation edits must use the guarded command: ${JSON.stringify(actions)}`);
					assert.ok(action?.command);
					assert.strictEqual(action.edit, undefined);
					return action.command;
				};
				const stale = await requestAction();
				const staleArgs = stale.arguments as [vscode.WorkspaceEdit, { uri: string; version: number | null }[]];
				assert.strictEqual(staleArgs[1].find((target) => target.uri === locUri.toString())?.version, loc?.version ?? null);
				loc ??= await vscode.workspace.openTextDocument(locUri);
				const userEdit = new vscode.WorkspaceEdit();
				userEdit.insert(loc.uri, new vscode.Position(1, 0), "# User edit\n");
				assert.ok(await vscode.workspace.applyEdit(userEdit));
				const changedText = loc.getText();
				assert.strictEqual(await vscode.commands.executeCommand(stale.command, ...staleArgs), false);
				assert.strictEqual(loc.getText(), changedText, "a stale action must not modify the target");
				const fresh = await requestAction();
				const freshArgs = fresh.arguments as unknown[];
				assert.strictEqual(await vscode.commands.executeCommand(fresh.command, ...freshArgs), true);
				assert.ok(loc.getText().includes('# User edit\n cwtools_live_setting:0 "English setting"\n cwtools_live_setting_desc:0 "TODO"'), JSON.stringify(loc.getText()));
			} finally {
				const restore = new vscode.WorkspaceEdit();
				restore.replace(document.uri, new vscode.Range(0, 0, document.lineCount, 0), originalScript);
				if (loc) restore.replace(loc.uri, new vscode.Range(0, 0, loc.lineCount, 0), originalLoc);
				await vscode.workspace.applyEdit(restore);
				if (loc) {
					await vscode.window.showTextDocument(loc);
					await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
				}
			}
		});
	}

	for (const initiallyOpen of [false, true]) {
		test(`rejects a stale localisation quick fix for an initially ${initiallyOpen ? "open" : "closed"} target and applies a fresh one`, async () => {
			await checkStaleLocalisation(initiallyOpen);
		});
	}

	test("switches rules folders and watches external rules files live", async function () {
		this.timeout(70_000);
		await withExternalRules(async ({ file, loads }) => {
			await fs.writeFile(file, rulesText("second", "third"));
			assert.ok(
				await waitUntil(() => loads(2).length > 0, 15_000),
				"an edit under the external rules folder should trigger a rules reload",
			);
		});
	});

	test("does not forward external rules events from the previously selected folder", async function () {
		this.timeout(90_000);
		await withExternalRules(async ({ root, notifications, sawWatcher }) => {
			const cfg = cwtoolsConfig();
			const replacement = await fs.mkdtemp(
				path.join(os.tmpdir(), "cwtools-rules-replacement-"),
			);
			try {
				await fs.writeFile(path.join(replacement, "replacement.cwt"), rulesText("replacement"));
				process.env.CWTOOLS_TEST_RULES_FOLDER = replacement;
				await cfg.update("rules_folder", replacement, vscode.ConfigurationTarget.Global);
				assert.ok(
					await waitUntil(() => sawWatcher(replacement), 15_000),
					"the replacement folder watcher should be installed",
				);
				assert.ok(
					await writeUntilDelivered(
						path.join(replacement, "probe.cwt"),
						() => notifications().length > 0,
					),
					"the replacement folder watcher should forward an edit once it is live",
				);
				const forwarded = notifications().length;
				await fs.writeFile(path.join(root, "stale.cwt"), rulesText("stale"));
				await wait(1_500);
				assert.deepStrictEqual(
					notifications().slice(forwarded),
					[],
					"events from the previous rules folder must not be forwarded",
				);
				await fs.writeFile(path.join(replacement, "current.cwt"), rulesText("current"));
				assert.ok(
					await waitUntil(() => notifications().length === forwarded + 1, 5_000),
					"the current folder should continue forwarding events",
				);
				assert.deepStrictEqual(notifications()[forwarded], [
					{
						uri: vscode.Uri.file(path.join(replacement, "current.cwt")).toString(),
						type: 1,
					},
				]);
			} finally {
				await fs.rm(replacement, { recursive: true, force: true });
			}
		});
	});

	test("collapses a burst of rules-file edits into one reload", async function () {
		this.timeout(70_000);
		await withExternalRules(async ({ root, loads, notifications }) => {
			// New files, not rewrites of one: the watcher may coalesce repeated
			// writes to a single path, which would make the burst a single event.
			// Span the first 500 ms window while keeping each gap below it.
			for (let i = 0; i < 6; i++) {
				await fs.writeFile(path.join(root, `burst${i}.cwt`), rulesText(`burst${i}`));
				await wait(150);
			}
			assert.ok(
				await waitUntil(() => loads(7).length > 0, 15_000),
				"the burst should reload the rules",
			);
			assert.ok(
				await waitUntil(() => notifications().length > 0, 5_000),
				"the burst should forward its watched-file events",
			);
			assert.deepStrictEqual(
				notifications(),
				[[
					...Array.from({ length: 6 }, (_, i) => ({
						uri: vscode.Uri.file(path.join(root, `burst${i}.cwt`)).toString(),
						type: 1 as const,
					})),
				]],
				"one notification should preserve every create event in order",
			);
			// Reloads are logged in order, so once this later edit's reload is in, a
			// second reload for the burst would be too.
			await fs.writeFile(path.join(root, "after.cwt"), rulesText("after"));
			assert.ok(
				await waitUntil(() => loads(8).length > 0, 15_000),
				"a later edit should reload again",
			);
			assert.ok(
				await waitUntil(() => notifications().length === 2, 5_000),
				"a later burst should be forwarded separately",
			);
			assert.strictEqual(loads(7).length, 1, "the burst should reload the rules once");
		});
	});

	test("leaves rules alone on external edits while rules.autoReload is off", async function () {
		this.timeout(70_000);
		await withExternalRules(async ({ root, file, loads, sawEvent, notifications }) => {
			const cfg = cwtoolsConfig();
			const offFile = path.join(root, "off.cwt");
			await cfg.update("rules.autoReload", false, vscode.ConfigurationTarget.Global);
			try {
				await fs.writeFile(offFile, rulesText("off"));
				assert.ok(
					await waitUntil(() => sawEvent(offFile), 15_000),
					"the edit should reach the watchers",
				);
				await fs.writeFile(path.join(root, "off-second.cwt"), rulesText("offSecond"));
				// A negative needs a window: three debounce periods after delivery.
				await wait(1_500);
				assert.strictEqual(loads(2).length, 0, "autoReload off should not reload");
				assert.deepStrictEqual(
					notifications(),
					[[
						{ uri: vscode.Uri.file(offFile).toString(), type: 1 },
						{ uri: vscode.Uri.file(path.join(root, "off-second.cwt")).toString(), type: 1 },
					]],
					"autoReload off should still forward both events in one notification",
				);
				await fs.writeFile(file, rulesText("changed"));
				assert.ok(
					await waitUntil(() => notifications().length === 2, 5_000),
					"changes should be forwarded with autoReload off",
				);
				assert.deepStrictEqual(notifications()[1], [
					{ uri: vscode.Uri.file(file).toString(), type: 2 },
				]);
				await fs.rm(offFile);
				assert.ok(
					await waitUntil(() => notifications().length === 3, 5_000),
					"deletes should be forwarded with autoReload off",
				);
				assert.deepStrictEqual(notifications()[2], [
					{ uri: vscode.Uri.file(offFile).toString(), type: 3 },
				]);
			} finally {
				await cfg.update("rules.autoReload", undefined, vscode.ConfigurationTarget.Global);
			}
			await fs.writeFile(path.join(root, "on.cwt"), rulesText("on"));
			assert.ok(
				await waitUntil(() => loads(3).length > 0, 15_000),
				"with autoReload back on, the watcher should reload again",
			);
			assert.strictEqual(loads(2).length, 0, "the edit made while off should never have reloaded");
		});
	});

	test("reloads edits after switching from external to workspace rules", async function () {
		this.timeout(90_000);
		await withExternalRules(async ({ loadsFrom, sawWatcher }) => {
			const workspaceRules = await fs.mkdtemp(
				path.join(SAMPLE_ROOT, ".cwtools-workspace-rules-"),
			);
			const rulesFile = path.join(workspaceRules, "live.cwt");
			try {
				await fs.writeFile(
					rulesFile,
					rulesText("inWorkspace", "inWorkspaceSecond"),
				);
				process.env.CWTOOLS_TEST_RULES_FOLDER = workspaceRules;
				await cwtoolsConfig().update(
					"rules_folder",
					workspaceRules,
					vscode.ConfigurationTarget.Global,
				);
				assert.ok(
					await waitUntil(
						() =>
							sawWatcher(workspaceRules) &&
							loadsFrom(workspaceRules, 2).length > 0,
						15_000,
					),
					"the in-workspace rules folder should load and install its watcher",
				);
				assert.ok(
					await writeUntilDelivered(
						rulesFile,
						() => loadsFrom(workspaceRules, 1).length > 0,
					),
					"an edit under the in-workspace rules folder should reload rules",
				);
			} finally {
				await fs.rm(workspaceRules, { recursive: true, force: true });
			}
		});
	});

	test("updates resolved scope hover output in the running server", async () => {
		await updateLiveSetting("hover.scopeDisplay", "context");
		await waitForHover(
			document.uri,
			ownerPosition,
			(text) => !text.includes("**Resolves to**: state"),
			"resolved scope should be hidden before the update",
		);

		await updateLiveSetting("hover.scopeDisplay", "resolved");
		const text = await waitForHover(
			document.uri,
			ownerPosition,
			(text) => text.includes("**Resolves to**: state"),
			"resolved scope should appear without restarting the server",
		);
		assert.ok(text.includes("**Resolves to**: state"));
	});

	test("keeps watching external rules files after a server restart", async function () {
		this.timeout(90_000);
		await withExternalRules(async ({ root, notifications }) => {
			await vscode.commands.executeCommand("cwtools.restartServer");
			const rulesFile = path.join(root, "restarted.cwt");
			const uri = vscode.Uri.file(rulesFile).toString();
			assert.ok(
				await writeUntilDelivered(rulesFile, () =>
					notifications().some((changes) =>
						changes.some((change) => change.uri === uri),
					),
				),
				"the restarted client should forward external rules edits",
			);
		});
	});
});
