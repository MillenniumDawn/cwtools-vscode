import cytoscape from "cytoscape";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vitest";
import { installGraph, node, render, resetGraphState, send, state } from "./support/graphHeadless";

beforeAll(installGraph);
afterEach(() => { vi.restoreAllMocks(); });
afterAll(() => { state.cores.forEach((core) => core.destroy()); vi.unstubAllGlobals(); });

async function flushExport() {
	await new Promise<void>((resolve) => setImmediate(resolve));
}

test("the installed canvas renderer supplies the unencoded raster used for export", () => {
	const canvas = cytoscape("renderer", "canvas") as { prototype: { bufferCanvasImage?: unknown } };
	expect(typeof canvas.prototype.bufferCanvasImage).toBe("function");
});

test.each([
	["PNG encoding", "encode failed", () => { state.encodeImage.mockRejectedValueOnce(new Error("encode failed")); }],
	["blob read", "read failed", () => { state.fileReaderFailure = new Error("read failed"); }],
])("reports %s export failures through the message dispatcher and allows retry", async (_kind, errorMessage, fail) => {
	resetGraphState();
	const cy = render([node("a")]);
	// A headless core has no canvas renderer. Mock just the unencoded layer,
	// leaving the actual export command, composition, and error handling intact.
	const graph = { width: 100, height: 80 };
	const bufferCanvasImage = vi.fn(() => graph);
	const renderer = (cy as typeof cy & { renderer(): object }).renderer();
	Object.assign(renderer, { bufferCanvasImage });
	fail();

	const unhandled: unknown[] = [];
	const onUnhandled = (reason: unknown) => { unhandled.push(reason); };
	process.on("unhandledRejection", onUnhandled);
	try {
		send({ command: "exportImage" });
		await flushExport();

		expect(unhandled).toEqual([]);
		expect(state.postMessage).toHaveBeenCalledWith({
			command: "showError",
			message: `CWTools: couldn't export graph image: ${errorMessage}.`,
		});
		expect(state.postMessage).not.toHaveBeenCalledWith(expect.objectContaining({ command: "saveImage" }));

		state.fileReaderFailure = undefined;
		send({ command: "exportImage" });
		await flushExport();

		expect(unhandled).toEqual([]);
		expect(bufferCanvasImage).toHaveBeenLastCalledWith({ full: true, scale: 1 });
		expect(state.ctx.drawImage).toHaveBeenLastCalledWith(graph, 0, 0);
		expect(state.encodeImage).toHaveBeenCalledTimes(2); // Once for each attempt.
		expect(state.postMessage).toHaveBeenLastCalledWith({ command: "saveImage", image: "b3ZlcmxheQ==" });
	} finally {
		process.off("unhandledRejection", onUnhandled);
	}
});
