// Run the browser dispatcher on a Node worker thread for the layout benchmark.
import { parentPort } from "node:worker_threads";

globalThis.self = { postMessage: (data) => parentPort.postMessage(data) };
await import("elkjs/lib/elk-worker.min.js");
parentPort.on("message", (data) => globalThis.self.onmessage({ data }));
