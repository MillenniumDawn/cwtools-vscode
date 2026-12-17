import cytoscape from "cytoscape";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { Worker } from "node:worker_threads";
import BundledElk, { type ElkNode } from "elkjs/lib/elk.bundled.js";
import { afterAll, afterEach, beforeAll, beforeEach, test, vi } from "vitest";
import type { GraphNode } from "../../src/common/graphTypes";
import type * as ElkWorker from "../../src/webview/elkWorker";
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

function measureHover(nodes: GraphNode[]) {
	const current = render(nodes);
	const legacy = legacyGraph(nodes);
	const ids = [0, 0.25, 0.5, 0.75, 1].map((fraction) =>
		nodes[Math.min(nodes.length - 1, Math.floor(nodes.length * fraction))].id);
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
	legacy.destroy();
}

test("hover enter, swap and leave on a large graph, class-based vs current", () => measureHover(tree(5000)), 300000);

// Extract the USA tree's prerequisite links, not references inside focus effects.
function focusTree(file: string) {
	const blocks = readFileSync(file, "utf8").replace(/#.*$/gm, "").split(/^\s*focus\s*=\s*\{/m).slice(1);
	const links = new Map<string, string[]>();
	for (const block of blocks) {
		const id = block.match(/^\s*id\s*=\s*([\w.]+)/m)?.[1];
		if (!id) throw new Error("missing focus ID");
		const prerequisites = [...block.matchAll(/\bprerequisite\s*=\s*\{([^}]*)\}/g)];
		links.set(id, prerequisites.flatMap((match) => [...match[1].matchAll(/\bfocus\s*=\s*([\w.]+)/g)].map((m) => m[1])));
	}
	return [...links].map(([id, targets]) => node(id, targets.filter((target) => links.has(target))));
}

// The headless graph harness substitutes both layouts. Time real ELK separately.
vi.mock("elkjs/lib/elk-worker.min.js", () => ({ default: "" }));
class Thread extends Worker {
	onmessage?: (event: { data: unknown }) => void;
	constructor() {
		super(resolve("extension/test/unit/support/elkWorker.mjs"));
		this.on("message", (data: unknown) => this.onmessage?.({ data }));
	}
}

const focusFile = resolve(process.env.CWTOOLS_CORPUS ?? "../Millennium-Dawn", "common/national_focus/05_usa.txt");
if (existsSync(focusFile)) {
	test("MD USA focus hover", () => measureHover(focusTree(focusFile)), 300000);
	test("MD USA focus layout and event loop delay", async () => {
		vi.useRealTimers();
		vi.stubGlobal("window", globalThis);
		vi.stubGlobal("Worker", Thread);
		const { default: WorkerElk, terminateElkWorkers } = await vi.importActual<typeof ElkWorker>("../../src/webview/elkWorker");
		const nodes = focusTree(focusFile);
		const edges = nodes.flatMap((n) => n.references.map((ref, i) => ({
			id: `${n.id}:${i}`, sources: [n.id], targets: [ref.key],
		})));
		const graph: ElkNode = {
			id: "root", edges, children: nodes.map(({ id }) => ({ id, width: 100, height: 40 })),
			layoutOptions: { "elk.algorithm": "layered", "elk.direction": "DOWN", "elk.edgeRouting": "SPLINES" },
		};
		const times = { bundled: [] as number[], worker: [] as number[] };
		const delay = { bundled: [] as number[], worker: [] as number[] };
		for (let round = 0; round < 6; round++) {
			const order = round % 2 ? (["worker", "bundled"] as const) : (["bundled", "worker"] as const);
			for (const which of order) {
				const input = structuredClone(graph);
				const start = performance.now();
				let last = start;
				let gap = 0;
				const tick = () => {
					const now = performance.now();
					gap = Math.max(gap, now - last);
					last = now;
				};
				const timer = setInterval(tick, 5);
				try {
					const elk = which === "worker" ? new WorkerElk() : new BundledElk();
					await elk.layout(input);
					tick();
					if (!input.children?.some((n) => n.y)) throw new Error("no positions returned");
					times[which].push(last - start);
					delay[which].push(gap);
				} finally {
					clearInterval(timer);
					terminateElkWorkers();
				}
			}
		}
		console.log(JSON.stringify({ nodes: nodes.length, edges: edges.length, layoutMs: times, maxTickGapMs: delay }));
	}, 300000);
}
