import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vitest";
import { installGraph, node, render, resetGraphState, state } from "./support/graphHeadless";
import { listenerCounts, scratchCollections, traverseHovers } from "./support/graphMeasurements";

beforeAll(installGraph);
beforeEach(() => { vi.useFakeTimers(); resetGraphState(); });
afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });
afterAll(() => { state.cores.forEach((core) => core.destroy()); vi.unstubAllGlobals(); });

test("tooltip listeners stay delegated and constant across graph sizes", () => {
	const counts = [10, 100, 500].map(listenerCounts);
	for (const count of counts) {
		expect(count.perNode, `${count.cy.nodes().length} nodes`).toBe(0);
		expect(count.core, `${count.cy.nodes().length} nodes`).toBeLessThanOrEqual(10);
		expect(count.core + count.perNode).toBe(counts[0].core + counts[0].perNode);
	}
});

test("hovering every node leaves no marked elements and keeps only the active hood highlighted", () => {
	const { cy } = listenerCounts(100);
	const dimmed = () => cy.elements().filter((ele) => ele.numericStyle("opacity") < 1).length;
	traverseHovers(cy);
	expect(scratchCollections(cy).map((entry) => entry.path)).toEqual([]);
	expect(cy.$(".highlight").length).toBe(0);
	expect(dimmed()).toBe(0);
	cy.$id("n0").emit("mouseover");
	expect(cy.$(".highlight").length).toBe(5);
	expect(dimmed()).toBe(cy.elements().length - 5);
	cy.$id("n1").emit("mouseover");
	expect(cy.$(".highlight").length).toBe(5);
	expect(cy.$id("n1").hasClass("highlight")).toBe(true);
	expect(dimmed()).toBe(cy.elements().length - 5);
	cy.$id("n0").emit("mouseout");
	expect(cy.$id("n1").hasClass("highlight")).toBe(true);
	cy.$id("n1").emit("mouseout");
	vi.runOnlyPendingTimers();
	expect(cy.$(".highlight").length).toBe(0);
	expect(dimmed()).toBe(0);
	expect(scratchCollections(cy).map((entry) => entry.path)).toEqual([]);
});

test("replacing a graph cancels a pending tooltip expansion and destroys the tooltip", () => {
	const cy = render([node("a")]);
	cy.$id("a").emit("mouseover");
	const tip = state.tips[0];
	expect(tip.props.onHidden).toBeUndefined();
	render([node("replacement")]);
	expect(tip.destroy).toHaveBeenCalledTimes(1);
	expect(cy.$id("a").scratch("_tooltip")).toBeUndefined();
	vi.advanceTimersByTime(1000);
	expect(tip.props.onHidden).toBeUndefined();
});

test("replacing a graph cancels a pending hover clear", () => {
	const cy = render([node("a"), node("b")]);
	cy.$id("a").emit("mouseover");
	cy.$id("a").emit("mouseout");
	expect(cy.$id("b").numericStyle("opacity")).toBe(0.5);
	const replacement = render([node("replacement"), node("other")]);
	const update = vi.spyOn(Object.getPrototypeOf(replacement.style()) as { update(): void }, "update");
	vi.advanceTimersByTime(1000);
	expect(cy.destroyed()).toBe(true);
	expect(update).not.toHaveBeenCalled();
	expect(replacement.$id("other").numericStyle("opacity")).toBe(1);
	update.mockRestore();
});

test("mouseout before first hover creates no tooltip state", () => {
	const cy = render([node("a")]);
	cy.$id("a").emit("mouseout");
	expect(state.tips).toHaveLength(0);
	expect(cy.$id("a").scratch("_tooltip")).toBeUndefined();
});

test("repeated hover schedules one expansion and preserves simple/expanded behavior", () => {
	const cy = render([node("a")]);
	cy.$id("a").emit("mouseover");
	cy.$id("a").emit("mouseover");
	expect(state.tips).toHaveLength(1);
	vi.advanceTimersByTime(1000);
	const tip = state.tips[0];
	expect(typeof tip.props.onHidden).toBe("function");
	cy.$id("a").emit("mouseout");
	expect(tip.hide).not.toHaveBeenCalled();
	(tip.props.onHidden as (instance: unknown) => void)(tip);
	expect(tip.props.onHidden).toBeUndefined();
	cy.$id("a").emit("mouseover");
	cy.$id("a").emit("mouseout");
	expect(tip.hide).toHaveBeenCalledTimes(1);
});
