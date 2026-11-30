import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vitest";
import type { GraphLayoutTiming } from "../../src/common/graphTypes";
import { completeLayout, installGraph, node, render, resetGraphState, send, state } from "./support/graphHeadless";

beforeAll(installGraph);
beforeEach(() => { vi.useFakeTimers(); resetGraphState(); });
afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });
afterAll(() => { state.cores.forEach((core) => core.destroy()); vi.unstubAllGlobals(); });

type TimingMessage = GraphLayoutTiming & { command: "graphLayoutTiming" };

const timings = () =>
	state.postMessage.mock.calls
		.map(([message]) => message as { command: string })
		.filter((message): message is TimingMessage => message.command === "graphLayoutTiming");

// Two nodes joined by an edge, plus one isolated node: three nodes, one edge.
const small = () => [node("isolated"), node("connected", ["target"]), node("target")];
// Three nodes, two edges.
const larger = () => [node("a", ["b", "c"]), node("b"), node("c")];

test("posts one elapsed record with the graph's counts when the layout completes", () => {
	render(small(), { completeLayouts: false, profiling: true });
	vi.advanceTimersByTime(250);
	expect(timings()).toEqual([]);

	completeLayout("elk");

	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 3, edges: 1, outcome: "completed", ms: 250 },
	]);
});

test("a graph of only isolated nodes completes without waiting for ELK", () => {
	render([node("a"), node("b")], { profiling: true });
	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 2, edges: 0, outcome: "completed", ms: 0 },
	]);
});

test.each([undefined, false])("profiling %s posts no timing", (profiling) => {
	render(small(), { completeLayouts: false, profiling });
	render(larger(), { completeLayouts: false, profiling });
	completeLayout("elk");
	render([node("a"), node("b")], { profiling });
	expect(timings()).toEqual([]);
});

test("a replacement graph reports the old run as superseded and times itself separately", () => {
	render([node("old", ["oldTarget"]), node("oldTarget")], { completeLayouts: false, profiling: true });
	const oldOwner = state.cores.length - 1;
	vi.advanceTimersByTime(100);

	render(larger(), { completeLayouts: false, profiling: true });
	const newOwner = state.cores.length - 1;
	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 2, edges: 1, outcome: "superseded", ms: 100 },
	]);

	// The discarded layout finishing late must not report for either graph.
	vi.advanceTimersByTime(40);
	completeLayout("elk", oldOwner);
	expect(timings()).toHaveLength(1);

	completeLayout("elk", newOwner);
	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 2, edges: 1, outcome: "superseded", ms: 100 },
		{ command: "graphLayoutTiming", nodes: 3, edges: 2, outcome: "completed", ms: 40 },
	]);
});

test("an import that replaces a graph mid-layout reports it as superseded", () => {
	render(small(), { completeLayouts: false, profiling: true });
	vi.advanceTimersByTime(30);

	send({
		command: "importJson",
		json: JSON.stringify({ elements: { nodes: [{ data: { id: "imported" } }] } }),
		settings: { wheelSensitivity: 1, profiling: true },
	});

	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 3, edges: 1, outcome: "superseded", ms: 30 },
	]);
});

test("an import with no layout in flight posts no timing", () => {
	send({
		command: "importJson",
		json: JSON.stringify({ elements: { nodes: [{ data: { id: "imported" } }] } }),
		settings: { wheelSensitivity: 1, profiling: true },
	});
	expect(timings()).toEqual([]);
});

test("a timeout is reported once and a late completion or replacement adds nothing", () => {
	render(small(), { completeLayouts: false, profiling: true });

	vi.advanceTimersByTime(60_000);
	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 3, edges: 1, outcome: "timeout", ms: 60_000 },
	]);

	completeLayout("elk");
	render(larger(), { completeLayouts: false, profiling: false });
	expect(timings()).toHaveLength(1);
});

test("a layout that throws is reported as failed, not as superseded", () => {
	state.layoutFailure = new Error("ELK failed");
	render(small(), { completeLayouts: false, profiling: true });

	expect(timings()).toEqual([
		{ command: "graphLayoutTiming", nodes: 3, edges: 1, outcome: "failed", ms: 0 },
	]);
	expect(state.postMessage).toHaveBeenCalledWith({
		command: "showError",
		message: "CWTools: couldn't lay out graph: ELK failed.",
	});
});
