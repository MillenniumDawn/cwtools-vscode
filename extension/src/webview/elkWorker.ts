import ELK from "elkjs/lib/elk-api.js";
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

export default class WorkerElk extends ELK {
	constructor() {
		super({ workerFactory: createWorker });
	}
}

// cytoscape-elk never releases its ELK, so the caller does when a layout ends.
export function terminateElkWorkers(): void {
	for (const worker of workers) worker.terminate();
	workers.clear();
}
