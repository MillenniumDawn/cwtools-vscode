import cytoscape from "cytoscape";
import { performance } from "node:perf_hooks";
import { afterAll, afterEach, beforeAll, beforeEach, test, vi } from "vitest";
import type { GraphNode } from "../../src/common/graphTypes";
import { installGraph, node, render, resetGraphState, state } from "./support/graphHeadless";

beforeAll(installGraph);
beforeEach(() => { vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] }); resetGraphState(); });
afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });
afterAll(() => { state.cores.forEach((core) => core.destroy()); vi.unstubAllGlobals(); });

// A focus-tree-shaped graph: every node points at the next one, even ones at the one after.
function tree(size: number): GraphNode[] {
	return Array.from({ length: size }, (_, i) =>
		node(`n${i}`, [i + 1, ...(i % 2 === 0 ? [i + 2] : [])].filter((k) => k < size).map((k) => `n${k}`)));
}

const median = (values: number[]) => [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)];

// The class-based hover this replaced, kept to time against the current one on
// the same elements. Its stylesheet carries the old semitransp opacity rules.
function legacyGraph(nodes: GraphNode[]) {
	const elements: cytoscape.ElementDefinition[] = nodes.map((n) => ({ group: "nodes", data: { id: n.id } }));
	for (const n of nodes) {
		for (const ref of n.references) elements.push({ group: "edges", data: { source: n.id, target: ref.key } });
	}
	const cy = cytoscape({ elements, headless: true, styleEnabled: true });
	cy.style([
		{ selector: "node", style: { "background-color": (ele: cytoscape.NodeSingular) => (ele.id() ? "#666" : "#AAA") } },
		{ selector: "edge", style: { width: 3, "line-color": "#ccc" } },
		{ selector: "node.highlight", style: { "border-color": "#FFF", "border-width": "2px" } },
		{ selector: "node.semitransp", style: { opacity: 0.5 } },
		{ selector: "edge.highlight", style: { "mid-target-arrow-color": "#FFF" } },
		{ selector: "edge.semitransp", style: { opacity: 0.2 } },
	]);
	return cy;
}

function legacyEnter(cy: cytoscape.Core, selected: cytoscape.NodeSingular) {
	const previous = cy.scratch("_hoverHood") as cytoscape.CollectionReturnValue | undefined;
	const hood = selected.closedNeighborhood();
	cy.batch(() => {
		if (previous) previous.removeClass("highlight").addClass("semitransp");
		else cy.elements().difference(hood).addClass("semitransp");
		hood.removeClass("semitransp").addClass("highlight");
	});
	cy.scratch("_hoverHood", hood);
}

function legacyLeave(cy: cytoscape.Core) {
	const hood = cy.scratch("_hoverHood") as cytoscape.CollectionReturnValue | undefined;
	cy.batch(() => {
		cy.elements().removeClass("semitransp");
		hood?.removeClass("highlight");
	});
	cy.removeScratch("_hoverHood");
}

test("hover enter, swap and leave on a large graph, class-based vs current", () => {
	const size = 5000;
	const nodes = tree(size);
	const current = render(nodes);
	const legacy = legacyGraph(nodes);
	const ids = [0, 1250, 2500, 3750, 4999].map((i) => `n${i}`);
	const timings = { legacy: { enter: [] as number[], swap: [] as number[], leave: [] as number[] }, current: { enter: [] as number[], swap: [] as number[], leave: [] as number[] } };
	const time = (into: number[], fn: () => void) => {
		const start = performance.now();
		fn();
		into.push(performance.now() - start);
	};
	for (let round = 0; round < 25; round++) {
		ids.forEach((id, i) => {
			const next = ids[(i + 1) % ids.length];
			// Alternate which implementation goes first so neither always runs warm.
			const order = (round + i) % 2 === 0 ? (["legacy", "current"] as const) : (["current", "legacy"] as const);
			for (const which of order) {
				const t = timings[which];
				if (which === "legacy") {
					time(t.enter, () => { legacyEnter(legacy, legacy.$id(id)); });
					time(t.swap, () => { legacyEnter(legacy, legacy.$id(next)); });
					time(t.leave, () => { legacyLeave(legacy); });
				} else {
					time(t.enter, () => { current.$id(id).emit("mouseover"); });
					time(t.swap, () => { current.$id(next).emit("mouseover"); });
					current.$id(next).emit("mouseout");
					time(t.leave, () => { vi.runOnlyPendingTimers(); });
				}
			}
		});
	}
	const summary = (t: typeof timings.legacy) => ({ enterMs: median(t.enter), swapMs: median(t.swap), leaveMs: median(t.leave) });
	console.log(JSON.stringify({
		nodes: current.nodes().length, edges: current.edges().length, samples: timings.legacy.enter.length,
		legacy: summary(timings.legacy), current: summary(timings.current),
	}));
}, 300000);
