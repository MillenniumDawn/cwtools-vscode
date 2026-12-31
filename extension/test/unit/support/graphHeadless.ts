import { vi } from "vitest";
import type cytoscape from "cytoscape";
import type { GraphNode } from "../../../src/common/graphTypes";

// Keep the real collection, event, style and graph algorithms. Only the browser
// surface and asynchronous layout engine are replaced; graph.ts and canvas.ts
// execute through their normal message dispatcher.
const state = vi.hoisted(() => ({
	cores: [] as cytoscape.Core[],
	layouts: [] as { name: string; ids: string[]; owner: number }[],
	layoutCallbacks: [] as Array<{ name: string; owner: number; callback: () => void; active: boolean }>,
	layoutFailure: undefined as Error | undefined,
	observerFailure: undefined as Error | undefined,
	layoutEvents: [] as string[],
	listener: undefined as ((event: { data: unknown }) => void) | undefined,
	postMessage: vi.fn(),
	setState: vi.fn(),
	terminateElkWorkers: vi.fn(),
	ctx: {
		save: vi.fn(), restore: vi.fn(), setTransform: vi.fn(),
		clearRect: vi.fn(), translate: vi.fn(), scale: vi.fn(),
		beginPath: vi.fn(), arc: vi.fn(), fill: vi.fn(), stroke: vi.fn(),
		fillText: vi.fn(), shadowBlur: 0, globalAlpha: 1,
	},
	container: {
		offsetWidth: 800, offsetHeight: 600, childNodes: [] as unknown[],
		appendChild: vi.fn(), replaceChildren: vi.fn(),
	},
	graphNotice: { textContent: "", hidden: true },
	dom: new Map<string, FakeElement>(),
	activeElement: null as FakeElement | null,
	tips: [] as { show: ReturnType<typeof vi.fn>; hide: ReturnType<typeof vi.fn>; destroy: ReturnType<typeof vi.fn>; setProps: (next: Record<string, unknown>) => void; props: Record<string, unknown> }[],
	encodeImage: vi.fn<(width: number, height: number) => Promise<Blob>>(),
	fileReaderFailure: undefined as Error | undefined,
}));

interface FakeElement {
	textContent: string;
	style: Record<string, unknown>;
	className: string;
	hidden: boolean;
	value: string;
	type: string;
	children: FakeElement[];
	listeners: Map<string, Array<() => void>>;
	onclick: (() => void) | null;
	onchange: (() => void) | null;
	appendChild(child: FakeElement): void;
	replaceChildren(): void;
	addEventListener(event: string, callback: () => void): void;
	setAttribute(name: string, value: string): void;
	focus(): void;
	cloneNode(): FakeElement;
	getContext?: () => typeof state.ctx;
}

function fakeElement(tag: string): FakeElement {
	return {
		textContent: "", style: {}, className: "", hidden: false, value: "", type: "",
		children: [], listeners: new Map(), onclick: null, onchange: null,
		appendChild(child) { this.children.push(child); if (tag === "select" && !this.value) this.value = child.value; },
		replaceChildren() { this.children = []; this.value = ""; },
		addEventListener(event, callback) { const list = this.listeners.get(event) ?? []; list.push(callback); this.listeners.set(event, list); },
		setAttribute() {}, focus() { state.activeElement = this; }, cloneNode() { return this; },
		...(tag === "canvas" ? { getContext: () => state.ctx } : {}),
	};
}

vi.mock("cytoscape", async (importOriginal) => {
	const actual = await importOriginal<{ default: typeof cytoscape }>();
	const real = actual.default;
	const wrapped = Object.assign((options?: cytoscape.CytoscapeOptions) => {
		const core = real({ ...options, container: undefined, headless: true, styleEnabled: true });
		core.container = () => state.container as unknown as HTMLElement;
		core.width = () => 800;
		core.height = () => 600;
		state.cores.push(core);
		return core;
	}, real);
	// canvas.ts registers an extension through the cytoscape factory itself.
	const factory = new Proxy(wrapped, {
		apply(target, thisArg, args) {
			return typeof args[0] === "string"
				? Reflect.apply(real, thisArg, args) as unknown
				: Reflect.apply(target, thisArg, args) as unknown;
		},
	});
	return { ...actual, default: factory };
});

vi.mock("cytoscape-elk", () => ({
	default: (factory: typeof cytoscape) => {
		for (const name of ["elk", "grid"]) {
			function Layout(this: {
				options: { eles: cytoscape.CollectionReturnValue };
				callback?: () => void;
				callbackRecord?: (typeof state.layoutCallbacks)[number];
				owner: number;
				one: (event: string, callback: () => void) => void;
				removeListener: (event: string, callback: () => void) => void;
			}, options: { eles: cytoscape.CollectionReturnValue }) {
				this.options = options;
				this.owner = state.cores.length - 1;
				this.one = (_event, callback) => { this.callback = callback; };
				this.removeListener = (_event, callback) => {
					if (this.callback === callback) {
						this.callback = undefined;
						if (this.callbackRecord) this.callbackRecord.active = false;
					}
				};
			}
			Object.defineProperty(Layout.prototype as object, "run", {
				value: function (this: {
					options: { eles: cytoscape.CollectionReturnValue };
					callback?: () => void;
					callbackRecord?: (typeof state.layoutCallbacks)[number];
					owner: number;
				}) {
					if (name === "elk" && state.layoutFailure) throw state.layoutFailure;
					state.layouts.push({ name, owner: this.owner, ids: this.options.eles.map((e) => e.id()) });
					state.layoutEvents.push(`${name}:run`);
					if (name === "elk") {
						this.callbackRecord = {
							name,
							owner: this.owner,
							callback: this.callback ?? (() => {}),
							active: true,
						};
						state.layoutCallbacks.push(this.callbackRecord);
					}
					return this;
				},
			});
			factory("layout", name, Layout);
		}
	},
}));
vi.mock("../../../src/webview/elkWorker", () => ({ terminateElkWorkers: state.terminateElkWorkers }));
vi.mock("cytoscape-popper", () => ({ default: () => {} }));
vi.mock("tippy.js", () => ({
	// Like the real instance: setProps merges and drops undefined values, and
	// every render evaluates the current content function.
	default: (_element: unknown, props: Record<string, unknown>) => {
		(props.content as () => unknown)();
		const tip = {
			props, show: vi.fn(), hide: vi.fn(), destroy: vi.fn(),
			setProps(next: Record<string, unknown>) {
				const merged: Record<string, unknown> = { ...this.props };
				for (const key of Object.keys(next)) {
					const value = next[key];
					if (value !== undefined) merged[key] = value;
				}
				(merged.content as () => unknown)();
				this.props = merged;
			},
		};
		state.tips.push(tip);
		return tip;
	},
}));

export async function installGraph() {
	state.dom.clear();
	state.activeElement = null;
	for (const id of ["graph-node", "graph-node-details", "graph-open-location", "graph-incoming", "graph-outgoing"]) {
		state.dom.set(id, fakeElement(id === "graph-node" ? "select" : "div"));
	}
	vi.stubGlobal("document", {
		documentElement: { style: { getPropertyValue: () => "#fff" } },
		get activeElement() { return state.activeElement; },
		getElementById: (id: string) => id === "graph-notice" ? state.graphNotice : state.dom.get(id) ?? state.container,
		createElement: (tag: string) => fakeElement(tag),
		createTextNode: (text: string) => Object.assign(fakeElement("text"), { textContent: text }),
	});
	vi.stubGlobal("window", {
		devicePixelRatio: 2,
		addEventListener: (_type: string, listener: typeof state.listener) => { state.listener = listener; },
	});
	vi.stubGlobal("MutationObserver", class {
		observe() { if (state.observerFailure) throw state.observerFailure; }
		disconnect() {}
	});
	vi.stubGlobal("acquireVsCodeApi", () => ({ postMessage: state.postMessage, setState: state.setState }));
	// exportImage draws on an OffscreenCanvas. This runtime has no renderer.
	vi.stubGlobal("OffscreenCanvas", class {
		constructor(readonly width: number, readonly height: number) {}
		getContext() { return state.ctx; }
		convertToBlob() { return state.encodeImage(this.width, this.height); }
	});
	vi.stubGlobal("FileReader", class {
		result = "";
		error: Error | null = null;
		onloadend: (() => void) | null = null;
		onerror: (() => void) | null = null;
		readAsDataURL() {
			const failure = state.fileReaderFailure;
			if (failure) {
				this.error = failure;
				this.onerror?.();
				return;
			}
			this.result = "data:image/png;base64,b3ZlcmxheQ==";
			this.onloadend?.();
		}
	});
	await import("../../../src/webview/graph");
}

export function send(message: unknown) {
	state.listener!({ data: message });
}

export function render(nodes: GraphNode[], options: { completeLayouts?: boolean; profiling?: boolean } = {}): cytoscape.Core {
	send({ command: "go", data: nodes, settings: { wheelSensitivity: 1, profiling: options.profiling } });
	if (options.completeLayouts !== false) completeLayout("elk");
	return state.cores[state.cores.length - 1];
}

export function completeLayout(name: string, owner = state.cores.length - 1) {
	const pending = state.layoutCallbacks.find((layout) => layout.name === name && layout.owner === owner && layout.active);
	if (pending) {
		state.layoutCallbacks.splice(state.layoutCallbacks.indexOf(pending), 1);
		pending.active = false;
		state.layoutEvents.push(`${name}:stop`);
		pending.callback();
	}
}

export function node(id: string, targets: string[] = []): GraphNode {
	return {
		id, name: id, isPrimary: true, entityType: "idea",
		references: targets.map((key) => ({ key, isOutgoing: true })),
		location: { filename: `${id}.txt`, line: 1, column: 0 },
	};
}

export function resetGraphState() {
	state.layouts.length = 0;
	state.layoutCallbacks.length = 0;
	state.layoutFailure = undefined;
	state.observerFailure = undefined;
	state.layoutEvents.length = 0;
	state.postMessage.mockClear();
	state.encodeImage.mockReset().mockResolvedValue(new Blob(["png"], { type: "image/png" }));
	state.fileReaderFailure = undefined;
	state.tips.length = 0;
	state.graphNotice.textContent = "";
	state.graphNotice.hidden = true;
	state.dom.forEach((element) => element.replaceChildren());
}

export { state };
