import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("elkjs/lib/elk-worker.min.js", () => ({ default: "self.onmessage = () => {};" }));

class FakeWorker {
	static all: FakeWorker[] = [];
	terminated = false;
	onmessage: ((event: unknown) => void) | null = null;
	constructor(readonly url: string) {
		FakeWorker.all.push(this);
	}
	postMessage() {}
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
