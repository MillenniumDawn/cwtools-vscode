import * as assert from "assert";
import * as path from "path";
import { beforeEach, suite, test, vi } from "vitest";
import { RelativePattern, Uri } from "vscode";
import type * as VscodeStub from "./_stubs/vscode";

type Kind = "create" | "change" | "delete";
type Listener = (uri: { fsPath: string }) => void;

const host = vi.hoisted(() => ({
	autoReload: true,
	watchers: [] as Array<{
		glob: unknown;
		disposed: boolean;
		fire: (kind: Kind, fsPath: string) => void;
	}>,
}));

const logger = vi.hoisted(() => ({ logError: vi.fn(), logInfo: vi.fn() }));

vi.mock("vscode", async (importOriginal) => {
	const original = await importOriginal<typeof VscodeStub>();
	return {
		...original,
		workspace: {
			getConfiguration: () => ({ get: () => host.autoReload }),
			getWorkspaceFolder: (uri: { fsPath: string }) =>
				uri.fsPath.startsWith(WORKSPACE + path.sep) ? {} : undefined,
			createFileSystemWatcher: (glob: unknown) => {
				const listeners: Record<Kind, Set<Listener>> = {
					create: new Set(),
					change: new Set(),
					delete: new Set(),
				};
				const subscribe = (kind: Kind) => (listener: Listener) => {
					listeners[kind].add(listener);
					return { dispose: () => listeners[kind].delete(listener) };
				};
				const watcher = {
					glob,
					disposed: false,
					fire: (kind: Kind, fsPath: string) => {
						for (const listener of listeners[kind]) listener(original.Uri.file(fsPath));
					},
					onDidCreate: subscribe("create"),
					onDidChange: subscribe("change"),
					onDidDelete: subscribe("delete"),
					dispose: () => {
						watcher.disposed = true;
					},
				};
				host.watchers.push(watcher);
				return watcher;
			},
		},
	};
});

vi.mock("vscode-languageclient/node", () => ({
	State: { Stopped: 1, Running: 2, Starting: 3, StartFailed: 4 },
}));

vi.mock("../../src/host/logger", async () =>
	(await import("./support/loggerMock")).mockLogger(logger),
);

import { State as ClientState } from "vscode-languageclient/node";
import { createRulesWatcher } from "../../src/host/rulesWatcher";

const WORKSPACE = path.resolve("/mod");
const EXTERNAL = path.resolve("/rules");
const OTHER = path.resolve("/other-rules");
const LOCAL = path.join(WORKSPACE, "rules");

const uri = (file: string) => Uri.file(file).toString();
const watched = () => host.watchers.filter((watcher) => !watcher.disposed);
const latest = () => host.watchers[host.watchers.length - 1];

function setup(rulesCache = EXTERNAL) {
	const actions = {
		reloadRules: vi.fn(() => Promise.resolve()),
		forwardChanges: vi.fn(() => Promise.resolve()),
		cacheChanged: vi.fn(() => watched().length),
	};
	const rules = createRulesWatcher(rulesCache, actions);
	rules.install();
	return { rules, actions };
}

suite("rules watcher", () => {
	beforeEach(() => {
		vi.useFakeTimers();
		host.autoReload = true;
		host.watchers.length = 0;
	});

	test("forwards a burst of external edits in order, then reloads once after 500 ms", async () => {
		const { actions } = setup();
		assert.deepStrictEqual(latest().glob, new RelativePattern(Uri.file(EXTERNAL), "**/*.cwt"));
		const first = path.join(EXTERNAL, "a.cwt");
		const second = path.join(EXTERNAL, "b.cwt");

		latest().fire("create", first);
		await vi.advanceTimersByTimeAsync(150);
		latest().fire("change", second);
		latest().fire("delete", first);
		await vi.advanceTimersByTimeAsync(499);
		assert.strictEqual(actions.forwardChanges.mock.calls.length, 0);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 0);

		await vi.advanceTimersByTimeAsync(1);
		assert.deepStrictEqual(actions.forwardChanges.mock.calls, [
			[
				[
					{ uri: uri(first), type: 1 },
					{ uri: uri(second), type: 2 },
					{ uri: uri(first), type: 3 },
				],
			],
		]);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 1);
		assert.ok(
			actions.forwardChanges.mock.invocationCallOrder[0] <
				actions.reloadRules.mock.invocationCallOrder[0],
		);
	});

	test("reloads for edits inside a workspace rules folder and forwards nothing", async () => {
		const { actions } = setup(LOCAL);
		assert.strictEqual(latest().glob, "**/*.cwt");

		latest().fire("change", path.join(WORKSPACE, "events", "a.cwt"));
		latest().fire("change", path.join(`${LOCAL}-old`, "a.cwt"));
		await vi.advanceTimersByTimeAsync(500);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 0);

		latest().fire("change", path.join(LOCAL, "nested", "a.cwt"));
		await vi.advanceTimersByTimeAsync(500);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 1);
		assert.strictEqual(actions.forwardChanges.mock.calls.length, 0);
	});

	test("rules.autoReload off stops the reload, not the forwarding", async () => {
		const { actions } = setup();

		host.autoReload = false;
		latest().fire("change", path.join(EXTERNAL, "a.cwt"));
		await vi.advanceTimersByTimeAsync(500);

		host.autoReload = true;
		latest().fire("change", path.join(EXTERNAL, "b.cwt"));
		host.autoReload = false;
		await vi.advanceTimersByTimeAsync(500);

		assert.strictEqual(actions.forwardChanges.mock.calls.length, 2);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 0);
	});

	test.each<[string, (rules: ReturnType<typeof setup>["rules"]) => void]>([
		["dispose", (rules) => void rules.dispose()],
		["a client stop", (rules) => rules.clientStateChanged(ClientState.Stopped)],
		["a failed client start", (rules) => rules.clientStateChanged(ClientState.StartFailed)],
		["pause", (rules) => void rules.pause()],
		["a cache change", (rules) => rules.changeCache(OTHER)],
	])("%s drops the pending debounces", async (_name, interrupt) => {
		const { rules, actions } = setup();
		latest().fire("change", path.join(EXTERNAL, "a.cwt"));
		assert.strictEqual(vi.getTimerCount(), 2);

		interrupt(rules);

		assert.strictEqual(vi.getTimerCount(), 0);
		await vi.advanceTimersByTimeAsync(500);
		assert.strictEqual(actions.forwardChanges.mock.calls.length, 0);
		assert.strictEqual(actions.reloadRules.mock.calls.length, 0);
	});

	test("watches nothing again after dispose", () => {
		const { rules } = setup();
		const resume = rules.pause();
		rules.dispose();

		resume();
		rules.install();
		rules.clientStateChanged(ClientState.Starting);
		rules.changeCache(OTHER);

		assert.strictEqual(watched().length, 0);
		assert.strictEqual(rules.isSelected(OTHER), false);
	});

	test.each([
		["stopped", ClientState.Stopped],
		["failed to start", ClientState.StartFailed],
	])("stays unwatched while the client has %s", (_name, state) => {
		const { rules } = setup();
		const resume = rules.pause();
		rules.clientStateChanged(state);

		resume();
		rules.changeCache(OTHER);
		assert.strictEqual(watched().length, 0);

		rules.clientStateChanged(ClientState.Starting);
		assert.strictEqual(watched().length, 1);
		assert.deepStrictEqual(latest().glob, new RelativePattern(Uri.file(OTHER), "**/*.cwt"));
	});

	test("resumes after a pause, without a second watcher if the client restarted meanwhile", () => {
		const { rules } = setup();
		rules.pause()();
		assert.strictEqual(watched().length, 1);

		const resume = rules.pause();
		rules.clientStateChanged(ClientState.Starting);
		resume();
		assert.strictEqual(watched().length, 1);
	});

	test("reports a new cache before watching it and ignores the current one", () => {
		const { rules, actions } = setup();
		rules.changeCache(EXTERNAL);
		assert.strictEqual(actions.cacheChanged.mock.calls.length, 0);
		assert.strictEqual(host.watchers.length, 1);

		rules.changeCache(LOCAL);

		assert.deepStrictEqual(actions.cacheChanged.mock.calls, [[LOCAL]]);
		assert.strictEqual(actions.cacheChanged.mock.results[0].value, 0);
		assert.strictEqual(watched().length, 1);
		assert.strictEqual(rules.rulesCache, LOCAL);
		assert.strictEqual(rules.isSelected(LOCAL), true);
		assert.strictEqual(rules.isSelected(EXTERNAL), false);
		assert.deepStrictEqual(logger.logInfo.mock.calls, [[`Watching rules in ${LOCAL}`]]);
	});
});
