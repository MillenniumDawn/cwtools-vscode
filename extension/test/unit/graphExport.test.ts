import cytoscape from "cytoscape";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vitest";
import { installGraph, node, render, resetGraphState, send, state } from "./support/graphHeadless";

beforeAll(installGraph);
afterEach(() => { vi.restoreAllMocks(); });
afterAll(() => { state.cores.forEach((core) => core.destroy()); vi.unstubAllGlobals(); });

async function flushExport() {
	await new Promise<void>((resolve) => setImmediate(resolve));
}

// A headless core has no canvas renderer. Mock just the drawing of the graph,
// leaving the actual export command, the overlay and the error handling intact.
function mockRenderer(cy: cytoscape.Core) {
	const elements = [{}];
	const drawElements = vi.fn();
	const renderer = (cy as typeof cy & { renderer(): object }).renderer();
	Object.assign(renderer, { drawElements, getCachedZSortedEles: () => elements });
	return { elements, drawElements };
}

test("the installed canvas renderer can draw the elements of an export", () => {
	const canvas = cytoscape("renderer", "canvas") as { prototype: Record<string, unknown> };
	expect(typeof canvas.prototype.drawElements).toBe("function");
	expect(typeof canvas.prototype.getCachedZSortedEles).toBe("function");
});

// Chromium leaves a canvas over 2^28 pixels or 65,535 pixels on a side empty.
test.each([
	["twice the size for a small graph", { x: 300, y: 200 }, 2],
	["a smaller scale for a large graph", { x: 31_000, y: 12_500 }, Math.sqrt(2 ** 27 / (31_082 * 12_582))],
	["a smaller scale for a wide graph", { x: 100_000, y: 0 }, 32_767 / 100_082],
])("exports %s", async (_name, position, scale) => {
	resetGraphState();
	const cy = render([node("a"), node("b")]);
	cy.$id("a").position({ x: 0, y: 0 });
	cy.$id("b").position(position);
	const { elements, drawElements } = mockRenderer(cy);
	state.ctx.scale.mockClear();
	state.ctx.arc.mockClear();

	send({ command: "exportImage" });
	await flushExport();

	const [width, height] = state.encodeImage.mock.calls[0];
	const box = cy.elements().boundingBox({});
	expect([box.w, box.h]).toEqual([position.x + 32, position.y + 32]);
	// The shadow of an outer node reaches 25 units past the box.
	expect(width).toBe(Math.ceil((box.w + 50) * scale));
	expect(height).toBe(Math.ceil((box.h + 50) * scale));
	expect(state.ctx.scale.mock.calls).toEqual([[scale, scale]]);
	expect(state.ctx.translate).toHaveBeenLastCalledWith(25 - box.x1, 25 - box.y1);
	expect(state.ctx.shadowBlur).toBe(25 * scale);
	expect(drawElements.mock.calls).toEqual([[state.ctx, elements]]);
	// The overlay goes over the graph.
	expect(state.ctx.arc).toHaveBeenCalledTimes(2);
	expect(drawElements.mock.invocationCallOrder[0]).toBeLessThan(state.ctx.arc.mock.invocationCallOrder[0]);
});

test.each([
	["PNG encoding", "encode failed", () => { state.encodeImage.mockRejectedValueOnce(new Error("encode failed")); }],
	["blob read", "read failed", () => { state.fileReaderFailure = new Error("read failed"); }],
])("reports %s export failures through the message dispatcher and allows retry", async (_kind, errorMessage, fail) => {
	resetGraphState();
	const { drawElements } = mockRenderer(render([node("a")]));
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
		expect(drawElements).toHaveBeenCalledTimes(2); // Once for each attempt.
		expect(state.encodeImage).toHaveBeenCalledTimes(2);
		expect(state.postMessage).toHaveBeenLastCalledWith({ command: "saveImage", image: "b3ZlcmxheQ==" });
	} finally {
		process.off("unhandledRejection", onUnhandled);
	}
});
