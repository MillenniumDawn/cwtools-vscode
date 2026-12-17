import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("elkjs/lib/elk-worker.min.js", () => ({ default: "self.onmessage = () => {};" }));

class FakeWorker {
	static all: FakeWorker[] = [];
	terminated = false;
	onmessage: ((event: unknown) => void) | null = null;
	constructor(readonly url: string) {
		FakeWorker.all.push(this);
	}
	postMessage(message: unknown) {
		structuredClone(message);
	}
	terminate() {
		this.terminated = true;
	}
}

const createObjectURL = vi.fn(() => "blob:elk");

beforeEach(() => {
	FakeWorker.all = [];
	vi.stubGlobal("Worker", FakeWorker);
	createObjectURL.mockClear();
	vi.spyOn(URL, "createObjectURL").mockImplementation(createObjectURL);
});

afterEach(() => {
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

test("each ELK runs in its own worker and none outlives terminateElkWorkers", async () => {
	const { default: WorkerElk, terminateElkWorkers } = await import("../../src/webview/elkWorker");
	// cytoscape-elk builds a new ELK per layout, with no arguments.
	new WorkerElk();
	new WorkerElk();
	expect(FakeWorker.all.map((worker) => worker.url)).toEqual(["blob:elk", "blob:elk"]);
	expect(createObjectURL).toHaveBeenCalledTimes(1);

	terminateElkWorkers();
	expect(FakeWorker.all.every((worker) => worker.terminated)).toBe(true);
});

test("only plain graph data crosses the worker boundary and positions return by ID", async () => {
	const { default: WorkerElk, terminateElkWorkers } = await import("../../src/webview/elkWorker");
	const elk = new WorkerElk();
	const _cyEle = { id: () => "not cloneable" };
	const a = { id: "a", x: 0, y: 0, width: 12, _cyEle };
	const b = { id: "b", x: 0, y: 0, _cyEle };
	const edge = { id: "ab", source: "a", target: "b", _cyEle };
	const graph = { id: "root", children: [a, b], edges: [edge] };
	const worker = FakeWorker.all[0];
	const send = vi.spyOn(worker, "postMessage");
	// cytoscape-elk uses ELK's older, singular source/target edge format.
	const done = elk.layout(graph as unknown as Parameters<typeof elk.layout>[0]);
	const message = send.mock.calls[0][0] as { id: number; graph: unknown };
	worker.onmessage!({ data: { id: message.id, data: {
		id: "root", children: [{ id: "b", x: 1, y: 40 }, { id: "a", x: 1, y: 2 }],
	} } });
	await done;
	expect(message.graph).toEqual({
		id: "root", children: [{ id: "a", x: 0, y: 0, width: 12 }, { id: "b", x: 0, y: 0 }],
		edges: [{ id: "ab", source: "a", target: "b" }],
	});
	expect(a).toMatchObject({ x: 1, y: 2, _cyEle });
	expect(b).toMatchObject({ x: 1, y: 40, _cyEle });
	terminateElkWorkers();
});

test("a layout whose worker never answers is cut off when the worker is terminated", async () => {
	vi.useFakeTimers();
	try {
		const { default: WorkerElk, terminateElkWorkers } = await import("../../src/webview/elkWorker");
		const elk = new WorkerElk();
		let settled = false;
		void elk.layout({ id: "root", children: [] }).then(
			() => { settled = true; },
			() => { settled = true; },
		);
		await vi.advanceTimersByTimeAsync(60_000);
		// Nothing on this thread was blocked, so the timer got to run.
		expect(settled).toBe(false);

		terminateElkWorkers();
		expect(FakeWorker.all[0]?.terminated).toBe(true);
	} finally {
		vi.useRealTimers();
	}
});
