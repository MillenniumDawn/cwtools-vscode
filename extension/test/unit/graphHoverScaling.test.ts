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

test("traversing every node keeps one tooltip instance and no per-node tooltip state", () => {
	const cy = render(Array.from({ length: 100 }, (_, i) => node(`n${i}`, [`n${(i + 1) % 100}`])));
	traverseHovers(cy);
	expect(state.tips).toHaveLength(1);
	expect(cy.$id("n0").scratch("_tooltip")).toBeUndefined();
	expect(cy.$id("n99").scratch("_tooltip")).toBeUndefined();
	cy.$id("n0").emit("mouseover");
	cy.$id("n99").emit("mouseover");
	expect(state.tips).toHaveLength(1);
});

test("a stale expanded onHidden cannot cancel or reset a retargeted hover", () => {
	const cy = render([node("a"), { ...node("b"), details: [{ key: "hp", values: ["7"] }] }]);
	cy.$id("a").emit("mouseover");
	vi.advanceTimersByTime(1000);
	const tip = state.tips[0];
	const staleOnHidden = tip.props.onHidden as (instance: unknown) => void;
	expect(typeof staleOnHidden).toBe("function");
	const setProps = vi.spyOn(tip, "setProps");
	cy.$id("b").emit("mouseover");
	expect(setProps).toHaveBeenCalledTimes(1);
	setProps.mockClear();
	// A late hide callback from the previous hover must not reset the
	// retargeted instance or cancel its pending expansion.
	staleOnHidden(tip);
	cy.$id("a").emit("mouseout");
	expect(setProps).not.toHaveBeenCalled();
	expect(tip.hide).not.toHaveBeenCalled();
	vi.advanceTimersByTime(1000);
	expect(setProps).toHaveBeenCalledTimes(1);
	const detail = (tip.props.content as () => HTMLElement)();
	expect(detail.children[0].children[2].children[0].children[1].textContent).toBe("7");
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
	const expandedOnHidden = tip.props.onHidden as (instance: unknown) => void;
	expandedOnHidden(tip);
	// Back to simple: the expanded reset is replaced (tippy merges setProps
	// and cannot clear a function prop with undefined) and interactivity off.
	expect(tip.props.onHidden).not.toBe(expandedOnHidden);
	expect(tip.props.interactive).toBe(false);
	cy.$id("a").emit("mouseover");
	cy.$id("a").emit("mouseout");
	// The simple mouseout hides exactly once and cancels its own scheduled
	// expansion, so nothing expands after the reset.
	vi.advanceTimersByTime(1000);
	expect(tip.props.interactive).toBe(false);
	expect(tip.hide).toHaveBeenCalledTimes(1);
});

test("same-node reentry still resets to simple when hidden before the next expansion", () => {
	const cy = render([node("a")]);
	cy.$id("a").emit("mouseover");
	vi.advanceTimersByTime(1000);
	const tip = state.tips[0];
	cy.$id("a").emit("mouseout");
	expect(tip.hide).not.toHaveBeenCalled();
	cy.$id("a").emit("mouseover");
	// Hidden before the re-entered hover's own expansion fires: the expanded
	// reset must still run instead of leaving stale expanded content armed.
	(tip.props.onHidden as (instance: unknown) => void)(tip);
	expect(tip.props.interactive).toBe(false);
	expect((tip.props.content as () => HTMLElement)().children[0].children).toHaveLength(2);
	vi.advanceTimersByTime(1000);
	expect(tip.props.interactive).toBe(false);
	cy.$id("a").emit("mouseout");
	expect(tip.hide).toHaveBeenCalledTimes(1);
});
