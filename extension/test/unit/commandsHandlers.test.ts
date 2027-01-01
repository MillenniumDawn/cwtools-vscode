import * as assert from "assert";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import { beforeEach, suite, test, vi } from "vitest";
import { LSPErrorCodes } from "vscode-languageserver-protocol";
import { CancellationError, ConfigurationTarget } from "vscode";
import type { ExtensionContext, LogOutputChannel, WebviewPanel } from "vscode";
import type * as VscodeStub from "./_stubs/vscode";
import type * as BaseGame from "../../src/host/baseGame";
import type { EditorTracker } from "../../src/host/documentLanguage";
import type { InitialScanOutcome } from "../../src/host/serverNotifications";
import type { LanguageClient } from "vscode-languageclient/node";

interface Serializer {
	deserializeWebviewPanel(panel: WebviewPanel, state: unknown): Promise<void>;
}

// registerCommands' handlers are the only seam between the palette entries and
// the server. The host suites run the happy path against the real server; these
// drive the captured handlers against a fake LanguageClient for the branches a
// healthy server never takes: stopped, unadvertised, failed, cancelled, and
// responses arriving out of order.

const state = vi.hoisted(() => {
	const registeredCommands = new Map<string, (...args: never[]) => unknown>();
	const serializers: Serializer[] = [];
	const initialiseGraph = vi.fn();
	const token = {
		isCancellationRequested: false,
		onCancellationRequested: () => ({ dispose: () => undefined }),
	};
	const withProgress = vi.fn(
		(
			_options: unknown,
			task: (
				progress: { report: (value: unknown) => void },
				cancelToken: unknown,
			) => Promise<unknown>,
		): Promise<unknown> => task({ report: () => undefined }, token),
	);
	return {
		registeredCommands,
		serializers,
		requestType: {},
		token,
		withProgress,
		showInformationMessage: vi.fn(),
		showQuickPick: vi.fn(),
		showOpenDialog: vi.fn(),
		executeCommand: vi.fn(),
		showWarningMessage: vi.fn(),
		readFile: vi.fn(),
		showErrorMessage: vi.fn(),
		showInputBox: vi.fn(),
		showSaveDialog: vi.fn(),
		activeTextEditor: undefined as object | undefined,
		resolvedGraphEntity: undefined as { entityType: string; name: string } | undefined,
		writeFile: vi.fn(),
		updateConfiguration: vi.fn(),
		findVanillaInstallations: vi.fn(),
		initialiseGraph,
	};
});

vi.mock("vscode", async (importOriginal) => {
	const original = await importOriginal<typeof VscodeStub>();
	return {
		...original,
		commands: {
			registerCommand: (id: string, handler: (...args: never[]) => unknown) => {
				state.registeredCommands.set(id, handler);
				return { dispose: () => undefined };
			},
			executeCommand: state.executeCommand,
		},
		window: {
			...original.window,
			get activeTextEditor() { return state.activeTextEditor; },
			withProgress: state.withProgress,
			showInformationMessage: state.showInformationMessage,
			showQuickPick: state.showQuickPick,
			showOpenDialog: state.showOpenDialog,
			showWarningMessage: state.showWarningMessage,
			showErrorMessage: state.showErrorMessage,
			showInputBox: state.showInputBox,
			showSaveDialog: state.showSaveDialog,
			registerWebviewPanelSerializer: (
				_viewType: string,
				serializer: Serializer,
			) => {
				state.serializers.push(serializer);
				return { dispose: () => undefined };
			},
		},
		workspace: {
			...original.workspace,
			getConfiguration: (section?: string) => ({
				...original.workspace.getConfiguration(section),
				update: state.updateConfiguration,
			}),
			fs: { writeFile: state.writeFile, readFile: state.readFile },
		},
	};
});

vi.mock("vscode-languageclient/node", () => ({
	ExecuteCommandRequest: { type: state.requestType },
}));

vi.mock("../../src/host/baseGame", async (importOriginal) => ({
	...(await importOriginal<typeof BaseGame>()),
	findVanillaInstallations: state.findVanillaInstallations,
}));

import {
	clearCommandAvailability,
	publishCommandAvailability,
	registerCommands,
} from "../../src/host/commands";
import { GAMES } from "../../src/host/games";
import { GraphPanel } from "../../src/host/graphPanel";
import { hostTimings, webviewTimings } from "../../src/host/hostTimings";
import { initializeLogger } from "../../src/host/logger";

const createPanel = vi.spyOn(GraphPanel, "create").mockImplementation(() => {
	GraphPanel.currentPanel = {
		initialiseGraph: state.initialiseGraph,
	} as unknown as GraphPanel;
});
const restorePanel = vi.spyOn(GraphPanel, "restore").mockImplementation(() => {
	const revived = {
		initialiseGraph: state.initialiseGraph,
	} as unknown as GraphPanel;
	GraphPanel.currentPanel = revived;
	return revived;
});

interface FakeClient {
	initializeResult: {
		capabilities: {
			executeCommandProvider: {
				commands: string[];
				workDoneProgress?: boolean;
			};
		};
	};
	onProgress: LanguageClient["onProgress"];
	isRunning: ReturnType<typeof vi.fn>;
	sendRequest: ReturnType<typeof vi.fn>;
}

function fakeClient(commands: string[], workDoneProgress = false): FakeClient {
	return {
		initializeResult: {
			capabilities: {
				executeCommandProvider: {
					commands,
					...(workDoneProgress ? { workDoneProgress: true } : {}),
				},
			},
		},
		onProgress: vi.fn(() => ({ dispose: () => undefined })),
		isRunning: vi.fn(() => true),
		sendRequest: vi.fn(),
	};
}

const READY: InitialScanOutcome = { kind: "ready", isCurrent: () => true };

function register(
	client: FakeClient,
	latestType = "",
	activeGame = "hoi4",
	initialScanDone = () => Promise.resolve(READY),
): void {
	const context = {
		extensionPath: "/ext",
		subscriptions: [],
	} as unknown as ExtensionContext;
	const tracker = {
		getLatestType: () => latestType,
	} as unknown as EditorTracker;
	registerCommands(
		context,
		client as unknown as LanguageClient,
		tracker,
		undefined,
		activeGame,
		initialScanDone,
	);
}

function handler(id: string): () => Promise<void> {
	const found = state.registeredCommands.get(id);
	assert.ok(found, `${id} must have a registered handler`);
	return found as () => Promise<void>;
}

interface Deferred<T> {
	promise: Promise<T>;
	resolve: (value: T) => void;
	reject: (reason?: unknown) => void;
}

function deferred<T>(): Deferred<T> {
	let resolve!: (value: T) => void;
	let reject!: (reason?: unknown) => void;
	const promise = new Promise<T>((resolvePromise, rejectPromise) => {
		resolve = resolvePromise;
		reject = rejectPromise;
	});
	return { promise, resolve, reject };
}

interface GraphRequest {
	entityType: unknown;
	depth: unknown;
	rootInstance: unknown;
	file: unknown;
	result: Deferred<unknown[]>;
}

// The state of a graph that starts from the open file.
const fileGraph = (entityType: string, depth: number) => ({
	source: "server",
	start: { entityType, file: "file:///test.txt" },
	depth,
});

function mockGraphRequests(): GraphRequest[] {
	const requests: GraphRequest[] = [];
	state.executeCommand.mockImplementation(
		(
			command: unknown,
			entityType: unknown,
			depth: unknown,
			rootInstance: unknown,
			file: unknown,
		) => {
			if (command === "getGraphEntityAtPosition") {
				return Promise.resolve(state.resolvedGraphEntity);
			}
			if (command !== "getGraphData") {
				return undefined;
			}
			const result = deferred<unknown[]>();
			requests.push({ entityType, depth, rootInstance, file, result });
			return result.promise;
		},
	);
	return requests;
}

const STOPPED =
	"CWTools: the language server is stopped. Run 'CWTools: Restart Server' to start it again.";
const bytes = (text: string) => new TextEncoder().encode(text);

suite("registered workspace commands", () => {
	beforeEach(() => {
		state.activeTextEditor = {
			selection: { active: { line: 2, character: 12 } },
			document: { uri: { toString: () => "file:///test.txt" } },
		};
		state.executeCommand.mockReset();
		state.resolvedGraphEntity = undefined;
		state.showInputBox.mockReset();
		state.showQuickPick.mockReset();
		state.showOpenDialog.mockReset();
		state.showWarningMessage.mockReset();
		state.updateConfiguration.mockReset();
		state.findVanillaInstallations.mockReset();
		state.readFile.mockReset();
		state.showSaveDialog.mockReset();
		GraphPanel.currentPanel = undefined;
		state.registeredCommands.clear();
	});

	suite("selectBaseGame", () => {
		let steam: string;
		beforeEach(() => {
			steam = fs.mkdtempSync(path.join(os.tmpdir(), "cwtools-base-game-"));
			return () => {
				fs.rmSync(steam, { recursive: true, force: true });
			};
		});
		// A folder of `game` as the store installs it, with what tells the game apart.
		const installed = (display: string): string => {
			const { contentHint } = GAMES.find((game) => game.display === display)!;
			fs.mkdirSync(path.join(steam, display, contentHint), { recursive: true });
			return path.join(steam, display);
		};

		test("writes a discovered installation to the active game's global setting", async () => {
			const install = installed("Hearts of Iron IV");
			state.findVanillaInstallations.mockResolvedValue([install]);
			state.showQuickPick.mockImplementation(
				(items: Array<{ folder?: string }>) => Promise.resolve(items[0]),
			);
			register(fakeClient([]), "", "hoi4");

			await handler("cwtools.selectBaseGame")();

			assert.deepStrictEqual(state.updateConfiguration.mock.calls, [
				["cache.hoi4", install, ConfigurationTarget.Global],
			]);
			assert.equal(state.showOpenDialog.mock.calls.length, 0);
		});

		test("browsing stores the chosen folder", async () => {
			state.findVanillaInstallations.mockResolvedValue([]);
			state.showQuickPick.mockImplementation(
				(items: Array<{ folder?: string }>) => Promise.resolve(items[0]),
			);
			const folder = installed("Europa Universalis IV");
			state.showOpenDialog.mockResolvedValue([{ fsPath: folder }]);
			register(fakeClient([]), "", "eu4");

			await handler("cwtools.selectBaseGame")();

			assert.deepStrictEqual(state.updateConfiguration.mock.calls, [
				["cache.eu4", folder, ConfigurationTarget.Global],
			]);
			assert.equal(state.showWarningMessage.mock.calls.length, 0);
		});

		test("a folder that is not the game's own is not stored", async () => {
			state.findVanillaInstallations.mockResolvedValue([]);
			state.showQuickPick.mockImplementation(
				(items: Array<{ folder?: string }>) => Promise.resolve(items[0]),
			);
			register(fakeClient([]), "", "hoi4");
			const game = installed("Hearts of Iron IV");
			for (const wrong of [
				steam,
				path.join(game, "common"),
				installed("Stellaris"),
				path.join(steam, "no such folder"),
			]) {
				state.showWarningMessage.mockReset();
				state.showOpenDialog.mockResolvedValue([{ fsPath: wrong }]);

				await handler("cwtools.selectBaseGame")();

				const [[message]] = state.showWarningMessage.mock.calls as [[string]];
				assert.ok(message.includes(`"${wrong}"`), message);
			}
			assert.deepStrictEqual(state.updateConfiguration.mock.calls, []);
		});
	});

	test("clears command availability contexts when the server stops", () => {
		clearCommandAvailability();

		assert.deepStrictEqual(state.executeCommand.mock.calls, [
			["setContext", "cwtoolsServerRunning", false],
			["setContext", "cwtoolsGraphAvailable", false],
			["setContext", "cwtoolsGraphFromHereAvailable", false],
			["setContext", "cwtoolsFixAllAvailable", false],
			["setContext", "cwtoolsFormatWorkspaceAvailable", false],
			["setContext", "cwtoolsValidateWorkspaceAvailable", false],
		]);
	});

	suite("publishCommandAvailability", () => {
		const published = () =>
			Object.fromEntries(
				state.executeCommand.mock.calls.map(([, key, value]) => [key, value]),
			) as Record<string, boolean>;

		test("sets each context from the commands the server advertises, in table order", () => {
			publishCommandAvailability(
				fakeClient(["getGraphData", "formatWorkspace"]) as unknown as LanguageClient,
			);

			assert.deepStrictEqual(state.executeCommand.mock.calls, [
				["setContext", "cwtoolsServerRunning", true],
				["setContext", "cwtoolsGraphAvailable", true],
				["setContext", "cwtoolsGraphFromHereAvailable", false],
				["setContext", "cwtoolsFixAllAvailable", false],
				["setContext", "cwtoolsFormatWorkspaceAvailable", true],
				["setContext", "cwtoolsValidateWorkspaceAvailable", false],
			]);
		});

		test("graph-from-here needs both the graph data and the cursor lookup", () => {
			publishCommandAvailability(
				fakeClient(["getGraphData", "getGraphEntityAtPosition"]) as unknown as LanguageClient,
			);
			assert.strictEqual(published().cwtoolsGraphFromHereAvailable, true);

			state.executeCommand.mockReset();
			publishCommandAvailability(
				fakeClient(["getGraphEntityAtPosition"]) as unknown as LanguageClient,
			);
			assert.strictEqual(published().cwtoolsGraphFromHereAvailable, false);
		});

		test("a server with no command list still marks itself running", () => {
			publishCommandAvailability({} as unknown as LanguageClient);

			assert.deepStrictEqual(Object.values(published()), [
				true,
				false,
				false,
				false,
				false,
				false,
			]);
		});

		test("reads the server's command list once", () => {
			let reads = 0;
			const client = {
				get initializeResult() {
					reads += 1;
					return { capabilities: { executeCommandProvider: { commands: [] } } };
				},
			};

			publishCommandAvailability(client as unknown as LanguageClient);

			assert.strictEqual(reads, 1);
		});
	});

	suite("graph requests", () => {
		test("showGraphFromHere resolves the indexed entity at the cursor and preserves it at a new depth", async () => {
			const requests = mockGraphRequests();
			state.resolvedGraphEntity = { entityType: "focus", name: "FOCUS_B" };
			register(fakeClient(["getGraphData", "getGraphEntityAtPosition"]), "focus");

			const pending = handler("cwtools.showGraphFromHere")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			assert.deepStrictEqual(state.executeCommand.mock.calls[0], [
				"getGraphEntityAtPosition",
				"file:///test.txt",
				2,
				12,
			]);
			assert.deepStrictEqual(
				[requests[0].entityType, requests[0].depth, requests[0].rootInstance],
				["focus", 3, "FOCUS_B"],
			);
			requests[0].result.resolve([{ id: "FOCUS_B" }]);
			await pending;
			state.showInputBox.mockResolvedValue("1");
			const recut = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));
			assert.deepStrictEqual(
				[requests[1].entityType, requests[1].depth, requests[1].rootInstance],
				["focus", 1, "FOCUS_B"],
			);
			requests[1].result.resolve([{ id: "FOCUS_B" }]);
			await recut;
		});

		test("uses the indexed type for an arbitrary-key entity in a multi-type file", async () => {
			const requests = mockGraphRequests();
			state.resolvedGraphEntity = { entityType: "decision", name: "my_decision" };
			register(fakeClient(["getGraphData", "getGraphEntityAtPosition"]), "focus");

			const pending = handler("cwtools.showGraphFromHere")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			assert.deepStrictEqual(
				[requests[0].entityType, requests[0].rootInstance],
				["decision", "my_decision"],
			);
			requests[0].result.resolve([{ id: "my_decision" }]);
			await pending;
		});

		test("showGraph starts from the open file, and a new depth redraws that graph", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");

			const shown = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([{ id: "test.1" }]);
			await shown;
			// VS Code has no active text editor while the graph has the focus.
			state.activeTextEditor = undefined;
			state.showInputBox.mockResolvedValue("1");
			const recut = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));
			requests[1].result.resolve([{ id: "test.1" }]);
			await recut;

			assert.deepStrictEqual(
				requests.map(({ entityType, depth, rootInstance, file }) => [
					entityType,
					depth,
					rootInstance,
					file,
				]),
				[
					["event", 3, null, "file:///test.txt"],
					["event", 1, null, "file:///test.txt"],
				],
			);
			assert.deepStrictEqual(
				state.initialiseGraph.mock.calls.map(([, , persisted]) => persisted as unknown),
				[fileGraph("event", 3), fileGraph("event", 1)],
			);
		});

		test("a new depth does not bring back the graph that an import replaced", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			const shown = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([{ id: "test.1" }]);
			await shown;
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/graph.json" }]);
			state.readFile.mockResolvedValue(bytes("imported"));
			await handler("cwtools.graphFromJson")();

			state.activeTextEditor = undefined;
			state.showInputBox.mockResolvedValue("1");
			await handler("cwtools.setGraphDepth")();

			assert.strictEqual(requests.length, 1);
			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [
				["CWTools: no graph for this file."],
			]);
		});

		test("showGraph leaves the panel alone when the file has nothing to draw", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");

			const shown = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([]);
			await shown;

			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [
				["CWTools: no graph for this file."],
			]);
			assert.deepStrictEqual(createPanel.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("showGraph reports that the server stopped instead of loading graph data", async () => {
			const client = fakeClient(["getGraphData"]);
			client.isRunning.mockReturnValue(false);
			register(client);

			await handler("cwtools.showGraph")();

			assert.deepStrictEqual(state.showWarningMessage.mock.calls, [[STOPPED]]);
			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
		});

		test("renders only the newest depth when responses resolve out of order", async () => {
			const requests = mockGraphRequests();
			state.showInputBox.mockResolvedValue("1");
			register(fakeClient(["getGraphData"]), "event");

			const oldRequest = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const newRequest = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));

			assert.deepStrictEqual(
				requests.map(({ entityType, depth }) => [entityType, depth]),
				[
					["event", 3],
					["event", 1],
				],
			);
			requests[1].result.resolve([{ id: "new" }]);
			await newRequest;
			requests[0].result.resolve([{ id: "old" }]);
			await oldRequest;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "new" }], 1, fileGraph("event", 1)],
			]);
		});

		test("does not revive a stale graph after the newest request is cancelled", async () => {
			const requests = mockGraphRequests();
			state.showInputBox.mockResolvedValue("1");
			register(fakeClient(["getGraphData"]), "event");

			const oldRequest = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const newRequest = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));

			requests[1].result.reject(new CancellationError());
			await newRequest;
			requests[0].result.resolve([{ id: "old" }]);
			await oldRequest;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("does not revive a stale graph after the newest request fails", async () => {
			const requests = mockGraphRequests();
			state.showInputBox.mockResolvedValue("1");
			register(fakeClient(["getGraphData"]), "event");

			const oldRequest = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const newRequest = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));

			requests[1].result.reject(new Error("newest failed"));
			await assert.rejects(newRequest, /newest failed/);
			requests[0].result.resolve([{ id: "old" }]);
			await oldRequest;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("ignores a stale rejection after the newest graph renders", async () => {
			const requests = mockGraphRequests();
			state.showInputBox.mockResolvedValue("1");
			register(fakeClient(["getGraphData"]), "event");

			const oldRequest = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const newRequest = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));

			requests[1].result.resolve([{ id: "new" }]);
			await newRequest;
			requests[0].result.reject(new Error("stale failed"));
			await oldRequest;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "new" }], 1, fileGraph("event", 1)],
			]);
		});

		test("keeps a newer import when an older server graph completes", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			const server = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/graph.json" }]);
			state.readFile.mockResolvedValue(bytes("new json"));

			await handler("cwtools.graphFromJson")();
			requests[0].result.resolve([{ id: "old" }]);
			await server;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				["new json", 1, { source: "json", fileName: "graph.json" }],
			]);
		});

		test("keeps a newer server graph when an older import finishes reading", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/graph.json" }]);
			const importBytes = deferred<Uint8Array>();
			state.readFile.mockReturnValue(importBytes.promise);

			const imported = handler("cwtools.graphFromJson")();
			await vi.waitFor(() => assert.strictEqual(state.readFile.mock.calls.length, 1));
			const server = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([{ id: "new" }]);
			await server;
			importBytes.resolve(bytes("old json"));
			await imported;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "new" }], 1, fileGraph("event", 3)],
			]);
		});

		test("renders only the last selected import when reads finish in reverse order", async () => {
			register(fakeClient([]));
			state.showOpenDialog
				.mockResolvedValueOnce([{ fsPath: "first.json" }])
				.mockResolvedValueOnce([{ fsPath: "second.json" }]);
			const firstBytes = deferred<Uint8Array>();
			const secondBytes = deferred<Uint8Array>();
			state.readFile
				.mockReturnValueOnce(firstBytes.promise)
				.mockReturnValueOnce(secondBytes.promise);

			const first = handler("cwtools.graphFromJson")();
			await vi.waitFor(() => assert.strictEqual(state.readFile.mock.calls.length, 1));
			const second = handler("cwtools.graphFromJson")();
			await vi.waitFor(() => assert.strictEqual(state.readFile.mock.calls.length, 2));
			secondBytes.resolve(bytes("second"));
			await second;
			firstBytes.resolve(bytes("first"));
			await first;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				["second", 1, { source: "json", fileName: "second.json" }],
			]);
		});

		test("does not supersede a pending server graph when the import dialog is cancelled", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			const server = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			state.showOpenDialog.mockResolvedValue(undefined);

			await handler("cwtools.graphFromJson")();
			requests[0].result.resolve([{ id: "pending" }]);
			await server;

			assert.deepStrictEqual(state.readFile.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "pending" }], 1, fileGraph("event", 3)],
			]);
		});

		test("does not supersede a pending import when the next import dialog is cancelled", async () => {
			register(fakeClient([]));
			state.showOpenDialog.mockResolvedValueOnce([{ fsPath: "/tmp/graph.json" }]);
			const importBytes = deferred<Uint8Array>();
			state.readFile.mockReturnValue(importBytes.promise);

			const imported = handler("cwtools.graphFromJson")();
			await vi.waitFor(() => assert.strictEqual(state.readFile.mock.calls.length, 1));
			state.showOpenDialog.mockResolvedValueOnce(undefined);
			await handler("cwtools.graphFromJson")();
			importBytes.resolve(bytes("pending"));
			await imported;

			assert.strictEqual(state.readFile.mock.calls.length, 1);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				["pending", 1, { source: "json", fileName: "graph.json" }],
			]);
		});

		test("a failed selected import still suppresses an older server result", async () => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			const server = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			state.showOpenDialog.mockResolvedValue([{ fsPath: "broken.json" }]);
			const read = deferred<Uint8Array>();
			state.readFile.mockReturnValue(read.promise);

			const selectedImport = handler("cwtools.graphFromJson")();
			await vi.waitFor(() => assert.strictEqual(state.readFile.mock.calls.length, 1));
			read.reject(new Error("unreadable import"));
			await assert.rejects(selectedImport, /unreadable import/);
			requests[0].result.resolve([{ id: "stale-server" }]);
			await server;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});
	});

	suite("cwtools.setGraphDepth", () => {
		interface InputBoxOptions {
			value: string;
			validateInput: (value: string) => string | undefined;
		}
		const prompts = () =>
			state.showInputBox.mock.calls.map(([options]) => options as InputBoxOptions);

		async function redrawAt(requests: GraphRequest[], answer: string): Promise<void> {
			const before = requests.length;
			state.showInputBox.mockResolvedValueOnce(answer);
			const pending = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, before + 1));
			requests[before].result.resolve([]);
			await pending;
		}

		test("the prompt accepts only whole numbers of at least 1", async () => {
			register(fakeClient(["getGraphData"]), "event");

			await handler("cwtools.setGraphDepth")();

			const { validateInput } = prompts()[0];
			for (const input of ["", " ", "0", "-2", "1.5", "abc", "9007199254740993"]) {
				assert.strictEqual(
					validateInput(input),
					"Please enter a whole number of at least 1",
					JSON.stringify(input),
				);
			}
			for (const input of ["1", "3", "12"]) {
				assert.strictEqual(validateInput(input), undefined, input);
			}
		});

		test.each(["0", undefined])("sends no request and keeps the remembered depth when the prompt answers %j", async (answer) => {
			const requests = mockGraphRequests();
			register(fakeClient(["getGraphData"]), "event");
			await redrawAt(requests, "2");

			state.showInputBox.mockResolvedValueOnce(answer);
			await handler("cwtools.setGraphDepth")();
			await handler("cwtools.setGraphDepth")();

			assert.deepStrictEqual(
				requests.map((request) => [request.entityType, request.depth]),
				[["event", 2]],
			);
			assert.deepStrictEqual(
				prompts().map((prompt) => prompt.value),
				["3", "2", "2"],
			);
		});
	});

	suite("graph panel restore after a window reload", () => {
		const webviewPanel = {} as WebviewPanel;
		const channelError = vi.fn();

		beforeEach(() => {
			initializeLogger({ error: channelError } as unknown as LogOutputChannel);
		});

		async function serializerFor(
			client: FakeClient,
			latestType = "event",
			initialScanDone?: () => Promise<InitialScanOutcome>,
		): Promise<Serializer> {
			state.serializers.length = 0;
			register(client, latestType, "hoi4", initialScanDone);
			await vi.waitFor(() => assert.strictEqual(state.serializers.length, 1));
			return state.serializers[0];
		}

		test.each([
			[
				{ entityType: "idea", file: "file:///ideas.txt" },
				["getGraphData", "idea", 4, null, "file:///ideas.txt"],
				["getGraphData", "idea", 2, null, "file:///ideas.txt"],
			],
			[
				{ entityType: "focus", rootInstance: "FOCUS_B" },
				["getGraphData", "focus", 4, "FOCUS_B"],
				["getGraphData", "focus", 2, "FOCUS_B"],
			],
		])("draws the persisted graph %j again, also at a new depth", async (start, request, recut) => {
			state.executeCommand.mockResolvedValue([{ id: "restored" }]);
			const serializer = await serializerFor(fakeClient(["getGraphData"]));

			await serializer.deserializeWebviewPanel(webviewPanel, {
				source: "server",
				start,
				depth: 4,
			});

			assert.deepStrictEqual(restorePanel.mock.calls, [["/ext", webviewPanel]]);
			assert.deepStrictEqual(state.executeCommand.mock.calls, [request]);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "restored" }], 1, { source: "server", start, depth: 4 }],
			]);

			state.showInputBox.mockResolvedValue("2");
			await handler("cwtools.setGraphDepth")();

			const [[prompt]] = state.showInputBox.mock.calls as [[{ value: string }]];
			assert.strictEqual(prompt.value, "4");
			assert.deepStrictEqual(state.executeCommand.mock.calls, [request, recut]);
		});

		// VS Code revives the panel while the server is still starting.
		test("waits for the first scan before it asks for the graph", async () => {
			const scan = deferred<InitialScanOutcome>();
			state.executeCommand.mockResolvedValue([{ id: "restored" }]);
			const serializer = await serializerFor(
				fakeClient(["getGraphData"]), "", () => scan.promise,
			);

			const restoring = serializer.deserializeWebviewPanel(
				webviewPanel,
				fileGraph("idea", 4),
			);
			await new Promise((resolve) => setImmediate(resolve));
			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			scan.resolve(READY);
			await restoring;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "restored" }], 1, fileGraph("idea", 4)],
			]);
			assert.deepStrictEqual(channelError.mock.calls, []);
		});

		test("stays quiet when the server stops before its first scan ends", async () => {
			const serializer = await serializerFor(fakeClient([]), "event", () =>
				Promise.resolve({ kind: "stopped", isCurrent: () => false }),
			);

			await serializer.deserializeWebviewPanel(webviewPanel, fileGraph("idea", 4));

			assert.deepStrictEqual(state.showWarningMessage.mock.calls, []);
			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("asks for nothing when the panel is closed during the first scan", async () => {
			const scan = deferred<InitialScanOutcome>();
			const serializer = await serializerFor(
				fakeClient(["getGraphData"]), "event", () => scan.promise,
			);

			const restoring = serializer.deserializeWebviewPanel(
				webviewPanel,
				fileGraph("idea", 4),
			);
			GraphPanel.currentPanel = undefined;
			scan.resolve(READY);
			await restoring;

			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("draws nothing when the panel is closed while the server builds the graph", async () => {
			const requests = mockGraphRequests();
			const serializer = await serializerFor(fakeClient(["getGraphData"]));

			const restoring = serializer.deserializeWebviewPanel(
				webviewPanel,
				fileGraph("idea", 4),
			);
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			GraphPanel.currentPanel = undefined;
			requests[0].result.resolve([{ id: "restored" }]);
			await restoring;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("keeps a graph that was imported during the first scan", async () => {
			const scan = deferred<InitialScanOutcome>();
			const serializer = await serializerFor(
				fakeClient(["getGraphData"]), "event", () => scan.promise,
			);
			const restoring = serializer.deserializeWebviewPanel(
				webviewPanel,
				fileGraph("idea", 4),
			);
			const revived = GraphPanel.currentPanel;
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/graph.json" }]);
			state.readFile.mockResolvedValue(bytes("imported"));
			createPanel.mockImplementationOnce(() => {
				GraphPanel.currentPanel = revived;
			});
			await handler("cwtools.graphFromJson")();
			scan.resolve(READY);
			await restoring;

			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				["imported", 1, { source: "json", fileName: "graph.json" }],
			]);
		});

		test("prompts for the export of a persisted JSON graph and renders the file picked", async () => {
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/graph.json" }]);
			state.readFile.mockResolvedValue(bytes("exported json"));
			const serializer = await serializerFor(fakeClient([]));

			await serializer.deserializeWebviewPanel(webviewPanel, { source: "json" });

			assert.deepStrictEqual(state.showOpenDialog.mock.calls, [
				[{ filters: { Json: ["json"] } }],
			]);
			assert.deepStrictEqual(state.readFile.mock.calls, [
				[{ fsPath: "/tmp/graph.json" }],
			]);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				["exported json", 1, { source: "json", fileName: "graph.json" }],
			]);
			assert.deepStrictEqual(
				createPanel.mock.calls,
				[],
				"a reload renders in the revived panel instead of revealing another",
			);
		});

		test("a new depth does not bring back a graph that was shown before the export was picked", async () => {
			const requests = mockGraphRequests();
			const serializer = await serializerFor(fakeClient(["getGraphData"]));
			const selection = deferred<object[]>();
			state.showOpenDialog.mockReturnValue(selection.promise);
			state.readFile.mockResolvedValue(bytes("exported json"));
			const restoring = serializer.deserializeWebviewPanel(webviewPanel, { source: "json" });
			const shown = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([{ id: "test.1" }]);
			await shown;
			selection.resolve([{ fsPath: "/tmp/graph.json" }]);
			await restoring;

			state.activeTextEditor = undefined;
			state.showInputBox.mockResolvedValue("1");
			await handler("cwtools.setGraphDepth")();

			assert.strictEqual(requests.length, 1);
			assert.strictEqual(state.initialiseGraph.mock.calls.length, 2);
		});

		test("tells the user and sends no request when nothing was persisted and no file type is active", async () => {
			const serializer = await serializerFor(fakeClient(["getGraphData"]), "");

			await serializer.deserializeWebviewPanel(webviewPanel, undefined);

			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [
				["CWTools: no graph for this file."],
			]);
			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("explains why a saved JSON graph cannot be restored when selection is canceled", async () => {
			state.showOpenDialog.mockResolvedValue(undefined);
			const serializer = await serializerFor(fakeClient([]));

			await serializer.deserializeWebviewPanel(webviewPanel, {
				source: "json",
				fileName: "saved-graph.json",
			});

			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [[
				"CWTools: graph data from a JSON export isn't persisted across reloads. Run 'CWTools: Recreate graph from json' to rebuild it.",
			]]);
			assert.deepStrictEqual(state.readFile.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("preserves a pending rooted graph when JSON restoration is cancelled", async () => {
			const requests = mockGraphRequests();
			state.resolvedGraphEntity = { entityType: "focus", name: "FOCUS_B" };
			const serializer = await serializerFor(
				fakeClient(["getGraphData", "getGraphEntityAtPosition"]), "focus",
			);
			const pending = handler("cwtools.showGraphFromHere")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const selection = deferred<undefined>();
			state.showOpenDialog.mockReturnValue(selection.promise);
			const restoring = serializer.deserializeWebviewPanel(webviewPanel, { source: "json" });
			requests[0].result.resolve([{ id: "FOCUS_B" }]);
			await pending;
			assert.deepStrictEqual(state.initialiseGraph.mock.calls[0][2], {
				source: "server",
				start: { entityType: "focus", rootInstance: "FOCUS_B" },
				depth: 3,
			});
			selection.resolve(undefined);
			await restoring;
			state.showInputBox.mockResolvedValue("1");
			const recut = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));
			assert.strictEqual(requests[1].rootInstance, "FOCUS_B");
			requests[1].result.resolve([]);
			await recut;
		});

		test("falls back to the open file and the current depth when state is absent", async () => {
			const requests = mockGraphRequests();
			const client = fakeClient(["getGraphData"]);
			const serializer = await serializerFor(client, "latest-type");
			state.showInputBox.mockResolvedValue("2");
			const depthChange = handler("cwtools.setGraphDepth")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			requests[0].result.resolve([{ id: "depth-update" }]);
			await depthChange;

			const restoring = serializer.deserializeWebviewPanel(webviewPanel, undefined);
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));
			assert.deepStrictEqual(
				[requests[1].entityType, requests[1].depth, requests[1].file],
				["latest-type", 2, "file:///test.txt"],
			);
			requests[1].result.resolve([{ id: "fallback" }]);
			await restoring;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "depth-update" }], 1, fileGraph("latest-type", 2)],
				[[{ id: "fallback" }], 1, fileGraph("latest-type", 2)],
			]);
		});

		test("warns when the restored server does not provide graph data", async () => {
			const serializer = await serializerFor(fakeClient([]));

			await serializer.deserializeWebviewPanel(webviewPanel, fileGraph("saved-type", 5));

			assert.deepStrictEqual(state.showWarningMessage.mock.calls, [[
				"CWTools: this language server doesn't provide graph data, so the graph can't be restored.",
			]]);
			assert.deepStrictEqual(state.executeCommand.mock.calls, []);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("logs failures reading a re-selected JSON graph", async () => {
			const channelError = vi.fn();
			initializeLogger({ error: channelError } as unknown as LogOutputChannel);
			state.showOpenDialog.mockResolvedValue([{ fsPath: "/tmp/rebuilt-graph.json" }]);
			state.readFile.mockRejectedValue(new Error("saved file could not be read"));
			const serializer = await serializerFor(fakeClient([]));

			await serializer.deserializeWebviewPanel(webviewPanel, {
				source: "json",
				fileName: "old-graph.json",
			});

			assert.deepStrictEqual(channelError.mock.calls, [[
				"graph panel restore failed: saved file could not be read",
			]]);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});

		test("keeps a newer show graph when the restore finishes later", async () => {
			const requests = mockGraphRequests();
			const serializer = await serializerFor(fakeClient(["getGraphData"]));
			const restore = serializer.deserializeWebviewPanel(webviewPanel, fileGraph("idea", 4));
			await vi.waitFor(() => assert.strictEqual(requests.length, 1));
			const show = handler("cwtools.showGraph")();
			await vi.waitFor(() => assert.strictEqual(requests.length, 2));

			requests[1].result.resolve([{ id: "new" }]);
			await show;
			requests[0].result.resolve([{ id: "restored" }]);
			await restore;

			assert.deepStrictEqual(state.initialiseGraph.mock.calls, [
				[[{ id: "new" }], 1, fileGraph("event", 3)],
			]);
		});

		test("logs a restore failure instead of rejecting", async () => {
			state.executeCommand.mockRejectedValue(new Error("server down"));
			const serializer = await serializerFor(fakeClient(["getGraphData"]));

			await assert.doesNotReject(
				serializer.deserializeWebviewPanel(webviewPanel, fileGraph("idea", 3)),
			);

			assert.deepStrictEqual(channelError.mock.calls, [
				["graph panel restore failed: server down"],
			]);
			assert.deepStrictEqual(state.initialiseGraph.mock.calls, []);
		});
	});

	for (const [command, unsupported] of [
		["fixAllWorkspace", "fixing the workspace"],
		["formatWorkspace", "formatting the workspace"],
	]) {
		suite(`cwtools.${command}`, () => {
			test("reports that the server stopped instead of sending a request", async () => {
				const client = fakeClient([command]);
				client.isRunning.mockReturnValue(false);
				register(client);

				await handler(`cwtools.${command}`)();

				assert.deepStrictEqual(state.showWarningMessage.mock.calls, [[STOPPED]]);
				assert.deepStrictEqual(client.sendRequest.mock.calls, []);
			});

			test("warns and sends nothing when the server doesn't advertise the command", async () => {
				const client = fakeClient(["getGraphData"]);
				register(client);

				await handler(`cwtools.${command}`)();

				assert.deepStrictEqual(state.showWarningMessage.mock.calls, [
					[
						`CWTools: this language server doesn't support ${unsupported}. Update the language server to enable it.`,
					],
				]);
				assert.deepStrictEqual(client.sendRequest.mock.calls, []);
			});

			test("shows a failure message when the server rejects", async () => {
				const client = fakeClient([command]);
				client.sendRequest.mockRejectedValue(new Error("boom"));
				register(client);

				await handler(`cwtools.${command}`)();

				assert.deepStrictEqual(state.showErrorMessage.mock.calls, [
					[`CWTools: ${command} failed: boom`],
				]);
				assert.deepStrictEqual(state.showInformationMessage.mock.calls, []);
			});

			test("stays silent when the request is cancelled", async () => {
				const client = fakeClient([command]);
				client.sendRequest.mockRejectedValue({
					code: LSPErrorCodes.RequestCancelled,
				});
				register(client);

				await handler(`cwtools.${command}`)();

				assert.deepStrictEqual(state.showErrorMessage.mock.calls, []);
				assert.deepStrictEqual(state.showInformationMessage.mock.calls, []);
			});
		});
	}

	for (const [command, title] of [
		["fixAllWorkspace", "CWTools: Fix all auto-fixable problems in workspace"],
		["formatWorkspace", "CWTools: Format workspace"],
	]) {
		test(`${command} carries a workDoneToken against a server that supports progress`, async () => {
			const client = fakeClient([command], true);
			client.sendRequest.mockResolvedValue("Changed 2 file(s)");
			register(client);

			await handler(`cwtools.${command}`)();

			assert.deepStrictEqual(state.withProgress.mock.calls[0]?.[0], {
				location: 15,
				title,
				cancellable: true,
			});
			const [type, params, cancellation] = client.sendRequest.mock.calls[0] as [
				unknown,
				{ command: string; arguments: unknown[]; workDoneToken?: string },
				unknown,
			];
			assert.strictEqual(type, state.requestType);
			assert.strictEqual(params.command, command);
			assert.deepStrictEqual(params.arguments, []);
			assert.match(params.workDoneToken ?? "", /^cwtools\/command\//);
			assert.strictEqual(cancellation, undefined);
			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [
				["CWTools: Changed 2 file(s)"],
			]);
		});
	}

	suite("cwtools.exportProfilingLog", () => {
		test("sends the exact request and saves the fetched log", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			const log = "phase=parse 12ms\nrss=31MB";
			client.sendRequest.mockResolvedValue(log);
			state.showSaveDialog.mockResolvedValue({ fsPath: "/tmp/prof.log" });
			register(client);

			await handler("cwtools.exportProfilingLog")();

			assert.deepStrictEqual(client.sendRequest.mock.calls, [
				[
					state.requestType,
					{ command: "exportProfilingLog", arguments: [] },
					state.token,
				],
			]);
			assert.deepStrictEqual(state.writeFile.mock.calls, [
				[{ fsPath: "/tmp/prof.log" }, Buffer.from(log, "utf8")],
			]);
			assert.deepStrictEqual(state.showInformationMessage.mock.calls, [
				["CWTools: profiling log written to /tmp/prof.log"],
			]);
		});

		test("appends the extension-host timings after the server log", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			client.sendRequest.mockResolvedValue("phase=parse 12ms\n");
			state.showSaveDialog.mockResolvedValue({ fsPath: "/tmp/prof.log" });
			vi.spyOn(hostTimings, "snapshot").mockReturnValueOnce([
				{ files: 7400, outcome: "unchanged", ms: 0.5 },
			]);
			register(client);

			await handler("cwtools.exportProfilingLog")();

			const [, written] = state.writeFile.mock.calls[0] as [unknown, Buffer];
			const text = written.toString("utf8");
			assert.ok(text.startsWith("phase=parse 12ms\n\n=== Extension-host timings"));
			assert.ok(text.endsWith("updateFileList outcome=unchanged files=7400 ms=0.500\n"));
		});

		test("saves the host timings when the server log is empty", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			client.sendRequest.mockResolvedValue("");
			state.showSaveDialog.mockResolvedValue({ fsPath: "/tmp/prof.log" });
			vi.spyOn(hostTimings, "snapshot").mockReturnValueOnce([
				{ files: 3, outcome: "created", ms: 1 },
			]);
			register(client);

			await handler("cwtools.exportProfilingLog")();

			const [, written] = state.writeFile.mock.calls[0] as [unknown, Buffer];
			assert.ok(written.toString("utf8").startsWith("=== Extension-host timings"));
			assert.deepStrictEqual(state.showWarningMessage.mock.calls, []);
		});

		test("saves the webview timings under their own heading when only they exist", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			client.sendRequest.mockResolvedValue("");
			state.showSaveDialog.mockResolvedValue({ fsPath: "/tmp/prof.log" });
			vi.spyOn(webviewTimings, "snapshot").mockReturnValueOnce([
				{ nodes: 500, edges: 1200, outcome: "completed", ms: 812.5 },
			]);
			register(client);

			await handler("cwtools.exportProfilingLog")();

			const [, written] = state.writeFile.mock.calls[0] as [unknown, Buffer];
			const text = written.toString("utf8");
			assert.ok(text.startsWith("=== Graph webview timings"));
			assert.ok(!text.includes("Extension-host timings"));
			assert.ok(text.endsWith("graphLayout outcome=completed nodes=500 edges=1200 ms=812.500\n"));
			assert.deepStrictEqual(state.showWarningMessage.mock.calls, []);
		});

		test("warns instead of saving an empty log", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			client.sendRequest.mockResolvedValue("");
			register(client);

			await handler("cwtools.exportProfilingLog")();

			assert.deepStrictEqual(state.showWarningMessage.mock.calls, [
				[
					"CWTools: profiling log is empty. Turn on 'cwtools.profiling', reload the window, reproduce the slowdown, then export.",
				],
			]);
			assert.deepStrictEqual(state.showSaveDialog.mock.calls, []);
			assert.deepStrictEqual(state.writeFile.mock.calls, []);
		});

		test("shows a failure message when the fetch rejects", async () => {
			const client = fakeClient(["exportProfilingLog"]);
			client.sendRequest.mockRejectedValue(new Error("boom"));
			register(client);

			await handler("cwtools.exportProfilingLog")();

			assert.deepStrictEqual(state.showErrorMessage.mock.calls, [
				["CWTools: could not fetch profiling log: boom"],
			]);
			assert.deepStrictEqual(state.writeFile.mock.calls, []);
		});
	});
});
