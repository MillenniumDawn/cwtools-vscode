import ELK, { type ElkLayoutArguments, type ElkNode } from "elkjs/lib/elk-api.js";
import elkWorkerSource from "elkjs/lib/elk-worker.min.js";

// cytoscape-elk builds `new ELK()` from elk.bundled.js, which lays out on the
// calling thread. esbuild aliases that module to this class so every layout
// runs in a worker instead, where the layout timeout can cut it off.
const workers = new Set<Worker>();
let workerUrl: string | undefined;

function createWorker(): Worker {
	workerUrl ??= URL.createObjectURL(
		new Blob([elkWorkerSource], { type: "text/javascript" }),
	);
	const worker = new Worker(workerUrl);
	workers.add(worker);
	return worker;
}

// cytoscape-elk attaches live elements to both nodes and edges.
function plain<T extends object>(element: T & { _cyEle?: unknown }) {
	const { _cyEle, ...copy } = element;
	return copy;
}

function workerGraph(node: ElkNode, originals: Map<string, ElkNode>): ElkNode {
	const copy = plain(node);
	if (node.children) {
		copy.children = node.children.map((child) => {
			originals.set(child.id, child);
			return workerGraph(child, originals);
		});
	}
	if (node.edges) copy.edges = node.edges.map(plain);
	return copy;
}

function applyPositions(node: ElkNode, originals: Map<string, ElkNode>): void {
	for (const child of node.children ?? []) {
		const original = originals.get(child.id);
		if (original) {
			original.x = child.x;
			original.y = child.y;
		}
		applyPositions(child, originals);
	}
}

export default class WorkerElk extends ELK {
	constructor() {
		super({ workerFactory: createWorker });
	}

	override async layout(graph: ElkNode, args?: ElkLayoutArguments): Promise<ElkNode> {
		const originals = new Map<string, ElkNode>();
		const result = await super.layout(workerGraph(graph, originals), args);
		// The plugin reads scratch nodes, not the promise's return value.
		applyPositions(result, originals);
		return result;
	}
}

// cytoscape-elk never releases its ELK, so the caller does when a layout ends.
export function terminateElkWorkers(): void {
	for (const worker of workers) worker.terminate();
	workers.clear();
}
