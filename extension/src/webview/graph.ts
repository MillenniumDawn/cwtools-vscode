import * as cyM from "cytoscape";
import type {
	CollectionReturnValue,
	EventObject,
	StylesheetJsonBlock,
} from "cytoscape";
import { registerCytoscapeCanvas } from "./canvas";
import cytoscapeelk from "cytoscape-elk";
import { terminateElkWorkers } from "./elkWorker";
import popper from "cytoscape-popper";
import type { Props } from "tippy.js";
import tippy, { type Instance } from "tippy.js";
import "tippy.js/dist/tippy.css";
import type {
	GraphLayoutOutcome,
	GraphLayoutTiming,
	GraphLocation,
	GraphPanelState,
	GraphReference,
	GraphNodeDetail,
} from "../common/graphTypes";
import { deriveNodeLabel } from "./graphLabel";

declare module "cytoscape" {
	interface Core {
		cyCanvas(options: { pixelRatio: string; zIndex: number }): {
			getCanvas(): HTMLCanvasElement;
			clear: (ctx: CanvasRenderingContext2D) => void;
			resetTransform(ctx: CanvasRenderingContext2D): void;
			setTransform: (ctx: CanvasRenderingContext2D) => void;
		};
	}
}

registerCytoscapeCanvas(cyM.default());
cyM.default.use(cytoscapeelk as cytoscape.Ext);
cyM.default.use(popper);

interface vscode {
	postMessage(message: unknown): void;
	setState(state: unknown): void;
}

declare const acquireVsCodeApi: () => vscode;
const vscode: vscode = acquireVsCodeApi();

const htmlEl = document.documentElement;
const vscodeFg = () =>
	htmlEl.style.getPropertyValue("--vscode-editor-foreground");
const vscodeBg = () =>
	htmlEl.style.getPropertyValue("--vscode-editor-background");

// Beyond these bounds the blur is invisible but still costs a full shadow
// pass per draw call, so drop it.
const SHADOW_NODE_LIMIT = 300;
const SHADOW_MIN_ZOOM = 0.4;
const SHADOW_BLUR = 25;
// Pixels per layout unit of an exported image. A node is 30 units wide.
const IMAGE_SCALE = 2;
// Half of what a canvas can hold in Chromium. A larger one stays empty.
const IMAGE_MAX_PIXELS = 2 ** 27;
const IMAGE_MAX_SIDE = 32_767;
const GRAPH_LAYOUT_TIMEOUT_MS = 60_000;
const HOVER_CLEAR_DELAY_MS = 100;

// The hovered closed neighborhood. Hover dims everything outside it, so the
// neighborhood is the only marked set: no class goes on the other elements and
// no complement collection is built. The opacity mappers and drawExtra read it
// through isDimmed. It is a module variable because a core scratch write
// restyles every element.
let _hoverHood: CollectionReturnValue | undefined;

function isDimmed(ele: cytoscape.SingularElementArgument): boolean {
	return _hoverHood !== undefined && !_hoverHood.contains(ele);
}

function drawExtra(
	nodes: cytoscape.NodeCollection,
	ctx: CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D,
	zoom: number,
	withShadows = true,
) {
	// Draw shadows under nodes
	ctx.shadowColor = "black";
	ctx.shadowBlur = withShadows ? SHADOW_BLUR * zoom : 0;
	ctx.font = "16px sans-serif";
	ctx.textAlign = "center";
	ctx.textBaseline = "middle";
	nodes.forEach((node) => {
		let label: string = node.scratch("_drawLabel") as string;
		if (label === undefined) {
			label = deriveNodeLabel(
				node.data("entityType"),
				node.data("abbreviation"),
			);
			node.scratch("_drawLabel", label);
		}
		const pos = node.position();

		ctx.fillStyle = node.data("isPrimary") ? "#EEE" : "#444";
		ctx.globalAlpha = isDimmed(node) ? 0.5 : 1;
		ctx.beginPath();
		ctx.arc(pos.x, pos.y, 15, 0, 2 * Math.PI, false);
		ctx.fill();
		ctx.fillStyle = "black";
		ctx.stroke();

		if (node.data("deadend_option")) {
			ctx.arc(pos.x, pos.y, 13, 0, 2 * Math.PI, false);
			ctx.stroke();
		}

		ctx.fillText(label, pos.x, pos.y);
	});
}

const style: StylesheetJsonBlock[] = [
	// the stylesheet for the graph
	{
		selector: "node",
		style: {
			"background-color": function (ele) {
				if (ele.data("isPrimary")) {
					return "#666";
				} else {
					return "#AAA";
				}
			},
			label: "data(label)",
			color: vscodeFg,
			"text-background-color": vscodeBg,
			"text-background-opacity": 0.8,
			"text-wrap": "wrap",
			"text-max-width": "200px",
			opacity: (ele: cytoscape.NodeSingular) => (isDimmed(ele) ? 0.5 : 1),
		},
	},

	{
		selector: "edge",
		style: {
			width: 3,
			"line-color": "#ccc",
			"mid-target-arrow-color": "#ccc",
			"mid-target-arrow-shape": "triangle",
			"curve-style": "haystack",
			opacity: (ele: cytoscape.EdgeSingular) => (isDimmed(ele) ? 0.2 : 1),
			"line-style": function (ele) {
				if (ele.data("isPrimary")) {
					return "solid";
				} else {
					return "dashed";
				}
			},
		},
	},
	{
		selector: "edge[label]",
		style: {
			label: "data(label)",
			color: vscodeFg,
			"text-background-color": vscodeBg,
			"text-background-opacity": 0.8,
		},
	},
	{
		selector: "node.highlight",
		style: {
			"border-color": "#FFF",
			"border-width": "2px",
		},
	},
	{
		selector: "edge.highlight",
		style: { "mid-target-arrow-color": "#FFF" },
	},
];
let _cy: cytoscape.Core | undefined;
let _accessibleSelection = "";
// The graph's single lazy tooltip (#1698), created on the first hover and
// destroyed with the graph: hovering many nodes must not allocate a tooltip,
// popper ref and handler set per node.
let _tooltip: Instance | undefined;
const _hoverTimers = new Set<NodeJS.Timeout>();
let _themeObserver: MutationObserver | undefined;
type TimingReporter = (outcome: GraphLayoutOutcome) => void;
let _pendingGraphLayout: {
	layout?: ReturnType<CollectionReturnValue["layout"]>;
	timeout?: NodeJS.Timeout;
	onStop?: () => void;
	timedOut?: boolean;
	reportTiming?: TimingReporter;
} | undefined;

// Times one layout run with the webview's own clock and posts it once. The
// counts and start time belong to this run, so a replacement graph cannot
// inherit them, and a later outcome for the same run is dropped.
function timingReporter(cy: cytoscape.Core, receivedAt: number): TimingReporter {
	const nodes = cy.nodes().length;
	const edges = cy.edges().length;
	let reported = false;
	return (outcome) => {
		if (reported) return;
		reported = true;
		const timing: GraphLayoutTiming = {
			nodes,
			edges,
			outcome,
			ms: performance.now() - receivedAt,
		};
		vscode.postMessage({ command: "graphLayoutTiming", ...timing });
	};
}

function cancelPendingGraphLayout() {
	const pending = _pendingGraphLayout;
	if (!pending) return;
	_pendingGraphLayout = undefined;
	pending.reportTiming?.("superseded");
	if (pending.timeout) clearTimeout(pending.timeout);
	if (pending.layout && pending.onStop) {
		pending.layout.removeListener("layoutstop", pending.onStop);
	}
	pending.layout?.stop();
	terminateElkWorkers();
}

function disposeCytoscape() {
	const chooser = document.getElementById("graph-node") as HTMLSelectElement | null;
	const details = document.getElementById("graph-node-details");
	const openLocation = document.getElementById("graph-open-location") as HTMLButtonElement | null;
	const incoming = document.getElementById("graph-incoming");
	const outgoing = document.getElementById("graph-outgoing");
	if (_cy && chooser?.value) _accessibleSelection = chooser.value;
	if (chooser) {
		chooser.onchange = null;
		chooser.replaceChildren();
	}
	if (details) details.replaceChildren();
	if (incoming) incoming.replaceChildren();
	if (outgoing) outgoing.replaceChildren();
	if (openLocation) {
		openLocation.onclick = null;
		openLocation.hidden = true;
		openLocation.textContent = "Open node location";
	}
	cancelPendingGraphLayout();
	_hoverTimers.forEach((timer) => clearTimeout(timer));
	_hoverTimers.clear();
	_hoverHood = undefined;
	_themeObserver?.disconnect();
	_themeObserver = undefined;
	_tooltip?.destroy();
	_tooltip = undefined;
	if (_cy) {
		_cy.destroy();
		_cy = undefined;
		document.getElementById("cy")!.replaceChildren();
	}
}

function initCytoscape(settings: settings): cytoscape.Core {
	disposeCytoscape();
	const cy = cyM.default({
		container: document.getElementById("cy"),
		minZoom: 0.1,
		maxZoom: 5,
		layout: { name: "preset", padding: 10 },
		pixelRatio: 1,
		wheelSensitivity: settings.wheelSensitivity,
	});
	_cy = cy;
	return cy;
}

function populateGraph(
	cy: cytoscape.Core,
	data: techNode[],
	edges: EdgeInput[],
) {
	const allIDs = new Set(data.map((el) => el.id));
	const nonPrimary = new Set(
		data.filter((el) => el.isPrimary === false).map((el) => el.id),
	);

	const elements: cytoscape.ElementDefinition[] = data.map((element) => ({
		group: "nodes",
		data: {
			id: element.id,
			label: element.name || element.id,
			isPrimary: element.isPrimary,
			entityType: element.entityType,
			abbreviation: element.abbreviation,
			entityTypeDisplayName: element.entityTypeDisplayName
				? element.entityTypeDisplayName
				: element.entityType,
			details: element.details,
			location: element.location,
		},
	}));

	for (const edge of edges) {
		if (allIDs.has(edge.source) && allIDs.has(edge.target)) {
			// An edge is primary only when both endpoints are primary; a single
			// non-primary endpoint demotes it. Compute it once here instead of
			// re-scanning every edge for each non-primary node (was O(nodes*edges)).
			const isPrimary = !(
				nonPrimary.has(edge.source) || nonPrimary.has(edge.target)
			);
			elements.push({
				group: "edges",
				data: {
					source: edge.source,
					target: edge.target,
					label: edge.label,
					isPrimary,
				},
			});
		}
	}

	cy.add(elements);
}

// One lazy tippy instance per graph (#1698): retargeted at each hovered node,
// whose content DOM and popper ref are the only ones built. A hover held a
// second expands to the detail table; hiding it restores the simple form.
function setupTooltips(cy: cytoscape.Core) {
	type HoverTarget = {
		node: cytoscape.NodeSingular;
		isSimple: boolean;
		simple: Partial<Props>;
		expanded: Partial<Props>;
	};
	let target: HoverTarget | undefined;
	let hoverTimeout: NodeJS.Timeout | undefined;

	const cancelExpansion = () => {
		if (hoverTimeout !== undefined) {
			clearTimeout(hoverTimeout);
			_hoverTimers.delete(hoverTimeout);
			hoverTimeout = undefined;
		}
	};
	const buildTip = (node: cytoscape.NodeSingular) => {
		const root = document.createElement("div");
		const strong = document.createElement("strong");
		const displayName: unknown = node.data("entityTypeDisplayName");
		strong.textContent = typeof displayName === "string" ? displayName : "";
		root.appendChild(strong);
		root.appendChild(document.createTextNode(`: ${String(node.data("id"))}`));
		return root;
	};
	const buildDetailTip = (node: cytoscape.NodeSingular) => {
		const root = buildTip(node);
		const table = document.createElement("table");
		table.className = "cwtools-table";
		const details: unknown = node.data("details");
		const detailsArr = Array.isArray(details) ? details.filter(isGraphNodeDetail) : [];
		if (detailsArr.length > 0) {
			for (const d of detailsArr) {
				const tr = document.createElement("tr");
				const tdKey = document.createElement("td");
				tdKey.textContent = d.key;
				const tdVals = document.createElement("td");
				tdVals.textContent = d.values.join(", ");
				tr.appendChild(tdKey);
				tr.appendChild(tdVals);
				table.appendChild(tr);
			}
		} else {
			const tr = document.createElement("tr");
			const td = document.createElement("td");
			td.className = "cwtools-text-center";
			td.textContent = "-";
			tr.appendChild(td);
			table.appendChild(tr);
		}
		root.appendChild(table);
		return root;
	};
	// tippy merges setProps and drops undefined values, so returning to the
	// simple form undoes the expanded props explicitly; `onHidden: undefined`
	// would leave the stale reset armed on the real instance.
	const noopOnHidden = () => undefined;
	const restoreSimple = (simple: Partial<Props>): Partial<Props> => ({
		...simple,
		interactive: false,
		onHidden: noopOnHidden,
	});
	// Per-node props capture the node and build its popper ref and content
	// lazily; a stale expanded onHidden only resets while its own hover is
	// current, so it cannot cancel or reset a retargeted hover.
	const hoverTarget = (node: cytoscape.NodeSingular): HoverTarget => {
		let ref: ReturnType<cytoscape.NodeSingular["popperRef"]> | undefined;
		let simpleTip: HTMLElement | undefined;
		let detailTip: HTMLElement | undefined;
		const rect = () => (ref ??= node.popperRef()).getBoundingClientRect();
		const self: HoverTarget = {
			node,
			isSimple: true,
			simple: {
				getReferenceClientRect: rect,
				content: () => {
					const content = document.createElement("div");
					simpleTip ??= buildTip(node);
					content.appendChild(simpleTip.cloneNode(true));
					return content;
				},
				sticky: true,
				trigger: "manual",
				delay: [null, 200],
			},
			expanded: {
				getReferenceClientRect: rect,
				content: () => {
					const content = document.createElement("div");
					detailTip ??= buildDetailTip(node);
					content.appendChild(detailTip.cloneNode(true));
					return content;
				},
				onHidden: (instance: Instance) => {
					if (self !== target) return;
					cancelExpansion();
					instance.setProps(restoreSimple(self.simple));
					self.isSimple = true;
				},
				sticky: true,
				interactive: true,
				trigger: "manual",
			},
		};
		return self;
	};
	cy.on("mouseover", "node", (event) => {
		const node = event.target as cytoscape.NodeSingular;
		// A pending expansion now belongs to a previous hover and is stale.
		cancelExpansion();
		const hovered: HoverTarget =
			target !== undefined && target.node === node ? target : hoverTarget(node);
		const retargeted = hovered !== target;
		target = hovered;
		const created = _tooltip === undefined;
		const instance = (_tooltip ??= tippy(document.createElement("div"), hovered.simple));
		if (retargeted && !created) {
			instance.setProps(restoreSimple(hovered.simple));
		}
		instance.show();
		const timer = setTimeout(() => {
			_hoverTimers.delete(timer);
			hoverTimeout = undefined;
			instance.setProps(hovered.expanded);
			hovered.isSimple = false;
		}, 1000);
		hoverTimeout = timer;
		_hoverTimers.add(timer);
	});
	cy.on("mouseout", "node", (event) => {
		// A late mouseout for a node hovered before a retarget must not hide
		// the tooltip that now targets the new node.
		if (target === undefined || event.target !== target.node) return;
		cancelExpansion();
		if (target.isSimple && _tooltip) {
			_tooltip.hide();
		}
	});
}

function runLayout(cy: cytoscape.Core, receivedAt?: number) {
	const reportTiming =
		receivedAt === undefined ? undefined : timingReporter(cy, receivedAt);
	const opts = {
		name: "elk",
		nodeDimensionsIncludeLabels: true,
		elk: {
			"elk.edgeRouting": "SPLINES",
			"elk.direction": "DOWN",
			"elk.aspectRatio": cy.width() / cy.height(),
			"elk.algorithm": "layered",
			"elk.layered.nodePlacement.bk.edgeStraightening": "NONE",
			"elk.layered.compaction.connectedComponents": true,
			"elk.hierarchyHandling": "SEPARATE_CHILDREN",
		},
	};

	// Degree includes self-loops: only truly isolated nodes go to the grid.
	// Keep all edges with the connected partition, including loop edges.
	const singles2 = cy.nodes().filter((node) => node.degree() === 0);
	const rest2 = cy.elements().difference(singles2);

	const opts2 = {
		name: "grid",
		condense: true,
		nodeDimensionsIncludeLabels: true,
	};
	const layoutSingles = (): boolean => {
		try {
			if (singles2.length > 0) {
				const lsingles = singles2.layout(opts2);
				lsingles.run();
				singles2.shift("y", (singles2.boundingBox({}).y2 + 10) * -1);
			}
			cy.fit();
			return true;
		} catch (error) {
			reportLayoutError(error);
			return false;
		}
	};

	// Layout completion: the isolated nodes are placed and the view is fitted.
	const completeLayout = () => {
		const placed = layoutSingles();
		reportTiming?.(placed ? "completed" : "failed");
	};

	if (rest2.length === 0) {
		completeLayout();
		return;
	}

	const pending: NonNullable<typeof _pendingGraphLayout> = { reportTiming };
	_pendingGraphLayout = pending;
	const isActive = () => _pendingGraphLayout === pending && _cy === cy && !cy.destroyed();
	const detach = () => {
		if (pending.timeout) clearTimeout(pending.timeout);
		if (pending.layout && pending.onStop) {
			pending.layout.removeListener("layoutstop", pending.onStop);
		}
		if (_pendingGraphLayout === pending) _pendingGraphLayout = undefined;
		terminateElkWorkers();
	};
	pending.onStop = () => {
		if (!isActive()) return;
		const timedOut = pending.timedOut === true;
		detach();
		if (timedOut) cy.fit();
		else completeLayout();
	};
	pending.timeout = setTimeout(() => {
		if (!isActive()) return;
		pending.timeout = undefined;
		pending.timedOut = true;
		// The layout runs in a worker, so this stops it for real.
		terminateElkWorkers();
		reportTiming?.("timeout");
		reportLayoutError(new Error("ELK layout did not finish within 60 seconds"));
		layoutSingles();
	}, GRAPH_LAYOUT_TIMEOUT_MS);
	try {
		pending.layout = rest2.layout(opts);
		pending.layout.one("layoutstop", pending.onStop);
		pending.layout.run();
	} catch (error) {
		if (!isActive()) return;
		// Before the cancel below, which would otherwise report this run as superseded.
		reportTiming?.("failed");
		cancelPendingGraphLayout();
		reportLayoutError(error);
		layoutSingles();
	}
}

function setupInteraction(
	cy: cytoscape.Core,
	layer: ReturnType<typeof cy.cyCanvas>,
	ctx: CanvasRenderingContext2D,
) {
	let tappedBefore: cytoscape.NodeSingular | null;
	let tappedTimeout: NodeJS.Timeout;

	cy.on("tap", function (event: EventObject) {
		const tappedNow = event.target as cytoscape.NodeSingular;
		if (tappedTimeout && tappedBefore) {
			clearTimeout(tappedTimeout);
		}
		if (tappedBefore === tappedNow) {
			tappedNow.trigger("doubleTap");
			tappedBefore = null;
		} else {
			tappedTimeout = setTimeout(function () {
				tappedBefore = null;
			}, 300);
			tappedBefore = tappedNow;
		}
	});
	cy.on("doubleTap", "node", function (event) {
		goToNode(
			(event.target as cytoscape.NodeSingular).data(
				"location",
			) as GraphLocation,
		);
	});

	// Retain only the current closed neighborhood. Dimming uses classes on
	// the graph; no complement collection survives an interaction. The clear
	// waits so a quick move to another node swaps hoods instead of restyling all.
	let hovered: cytoscape.NodeSingular | undefined;
	let clearTimer: NodeJS.Timeout | undefined;
	const cancelClear = () => {
		if (clearTimer !== undefined) {
			clearTimeout(clearTimer);
			_hoverTimers.delete(clearTimer);
			clearTimer = undefined;
		}
	};
	cy.on("mouseover", "node", function (event) {
		const selected = event.target as cytoscape.NodeSingular;
		const previous = _hoverHood;
		const hood = selected.closedNeighborhood();
		cancelClear();
		// Set before the class changes below: they restyle through isDimmed.
		_hoverHood = hood;
		cy.batch(() => {
			previous?.removeClass("highlight");
			hood.addClass("highlight");
		});
		// A swap restyles only the two hoods above. Entering restyles everything.
		if (!previous) cy.style().update();
		hovered = selected;
	});
	cy.on("mouseout", "node", function (event) {
		if (event.target !== hovered) {
			return;
		}
		cancelClear();
		const timer = setTimeout(() => {
			_hoverTimers.delete(timer);
			clearTimer = undefined;
			const hood = _hoverHood;
			_hoverHood = undefined;
			hood?.removeClass("highlight");
			cy.style().update();
			hovered = undefined;
		}, HOVER_CLEAR_DELAY_MS);
		clearTimer = timer;
		_hoverTimers.add(timer);
	});

	cy.on("render", function () {
		layer.resetTransform(ctx);
		layer.clear(ctx);
		layer.setTransform(ctx);
		const nodes = cy.nodes();
		const zoom = cy.zoom();
		// Only this pass sees the viewport: skip node bodies whose bounding box
		// misses cy.extent(), including ones that merely cross its edge. Export
		// still hands the full cy.nodes() collection to drawExtra. A shadow reaches
		// SHADOW_BLUR / devicePixelRatio model units past a body at any zoom, so
		// pad by that while the zoom allows shadows.
		const pad = zoom >= SHADOW_MIN_ZOOM ? SHADOW_BLUR / (window.devicePixelRatio || 1) : 0;
		const extent = cy.extent();
		const drawn = nodes.filter((node) => {
			const box = node.boundingBox({ includeLabels: false });
			return box.x1 <= extent.x2 + pad && box.x2 >= extent.x1 - pad &&
				box.y1 <= extent.y2 + pad && box.y2 >= extent.y1 - pad;
		});
		drawExtra(
			drawn,
			ctx,
			zoom,
			drawn.length <= SHADOW_NODE_LIMIT && zoom >= SHADOW_MIN_ZOOM,
		);
	});
}

type CytoscapeJson = {
	elements:
		| {
				nodes?: cytoscape.ElementDefinition[];
				edges?: cytoscape.ElementDefinition[];
		  }
		| cytoscape.ElementDefinition[];
} & Record<string, unknown>;

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isCytoscapeElement(value: unknown): boolean {
	return (
		isRecord(value) &&
		isRecord(value.data) &&
		typeof value.data.id === "string" &&
		value.data.id.length > 0
	);
}

function isCytoscapeElements(value: unknown): boolean {
	return Array.isArray(value) && value.every(isCytoscapeElement);
}

function isCytoscapeJson(value: unknown): value is CytoscapeJson {
	if (!isRecord(value)) {
		return false;
	}
	const elements = value.elements;
	if (Array.isArray(elements)) {
		return isCytoscapeElements(elements);
	}
	return (
		isRecord(elements) &&
		(elements.nodes === undefined || isCytoscapeElements(elements.nodes)) &&
		(elements.edges === undefined || isCytoscapeElements(elements.edges))
	);
}

function isGraphNodeDetail(value: unknown): value is GraphNodeDetail {
	return isRecord(value) && typeof value.key === "string" &&
		Array.isArray(value.values) && value.values.every((v: unknown) => typeof v === "string");
}

function isGraphLocation(value: unknown): value is GraphLocation {
	return isRecord(value) && typeof value.filename === "string" && value.filename.length > 0 &&
		typeof value.line === "number" && Number.isSafeInteger(value.line) && value.line >= 1 &&
		typeof value.column === "number" && Number.isSafeInteger(value.column) && value.column >= 0;
}

class GraphMetadataError extends Error {}

function validateImportedMetadata(json: CytoscapeJson) {
	const elements = Array.isArray(json.elements) ? json.elements : json.elements.nodes ?? [];
	for (const element of elements) {
		const data: unknown = element.data;
		if (!isRecord(data)) {
			continue;
		}
		// Imported IDs may contain command links rendered by host notifications.
		// Keep validation errors independent of all imported field values.
		if (data.entityTypeDisplayName !== undefined && typeof data.entityTypeDisplayName !== "string") {
			throw new GraphMetadataError("a node has an invalid entityTypeDisplayName (expected a string)");
		}
		if (data.details !== undefined &&
			(!Array.isArray(data.details) || !data.details.every(isGraphNodeDetail))) {
			throw new GraphMetadataError("a node has invalid details (expected string keys and arrays of strings)");
		}
		if (data.location !== undefined && !isGraphLocation(data.location)) {
			throw new GraphMetadataError("a node has an invalid location (expected filename and whole-number line/column coordinates)");
		}
	}
}

function reportImportError(fileName: string | undefined, detail?: string) {
	const source = fileName ? `"${fileName}"` : "the selected JSON file";
	vscode.postMessage({
		command: "showError",
		message: detail
			? `CWTools: couldn't import ${source}: ${detail}.`
			: `CWTools: couldn't import ${source}: it isn't valid Cytoscape graph JSON.`,
	});
}

function setupAccessibleGraph(cy: cytoscape.Core) {
	const chooser = document.getElementById("graph-node") as HTMLSelectElement | null;
	const details = document.getElementById("graph-node-details");
	const openLocation = document.getElementById("graph-open-location") as HTMLButtonElement | null;
	const incoming = document.getElementById("graph-incoming");
	const outgoing = document.getElementById("graph-outgoing");
	if (!chooser || !details || !openLocation || !incoming || !outgoing) return;

	const inspect = (id: string) => {
		const node = cy.$id(id);
		if (node.empty() || !node.visible()) return;
		details.replaceChildren();
		const heading = document.createElement("p");
		const entityType: unknown = node.data("entityTypeDisplayName") ?? node.data("entityType");
		const label = String(node.data("label") ?? node.id());
		heading.textContent = typeof entityType === "string" && entityType.length > 0
			? `${entityType}: ${label} (${node.id()})`
			: `${label} (${node.id()})`;
		details.appendChild(heading);
		const nodeDetails: unknown = node.data("details");
		if (Array.isArray(nodeDetails)) {
			for (const detail of nodeDetails.filter(isGraphNodeDetail)) {
				const item = document.createElement("p");
				item.textContent = `${detail.key}: ${detail.values.join(", ")}`;
				details.appendChild(item);
			}
		}
		const location: unknown = node.data("location");
		openLocation.hidden = !isGraphLocation(location);
		if (isGraphLocation(location)) {
			const source = document.createElement("p");
			source.textContent = `${location.filename}:${location.line}`;
			details.appendChild(source);
			openLocation.textContent = `Open ${location.filename}:${location.line}`;
		} else {
			openLocation.textContent = "Open node location";
		}
		openLocation.onclick = isGraphLocation(location) ? () => goToNode(location) : null;

		type RelatedNode = { node: cytoscape.NodeSingular; labels: Set<string> };
		const incomingNodes = new Map<string, RelatedNode>();
		const outgoingNodes = new Map<string, RelatedNode>();
		node.connectedEdges().filter(":visible").forEach((edge) => {
			const source = edge.source();
			const target = edge.target();
			if (!source.visible() || !target.visible()) return;
			const edgeLabel: unknown = edge.data("label");
			const addRelated = (relationships: Map<string, RelatedNode>, neighbor: cytoscape.NodeSingular) => {
				const related = relationships.get(neighbor.id()) ?? { node: neighbor, labels: new Set<string>() };
				if (typeof edgeLabel === "string" && edgeLabel.length > 0) related.labels.add(edgeLabel);
				relationships.set(neighbor.id(), related);
			};
			if (target.id() === node.id()) addRelated(incomingNodes, source);
			if (source.id() === node.id()) addRelated(outgoingNodes, target);
		});

		const fillRelations = (
			list: HTMLElement,
			neighbors: Map<string, RelatedNode>,
			direction: "incoming" | "outgoing",
		) => {
			list.replaceChildren();
			for (const { node: neighbor, labels } of neighbors.values()) {
				const item = document.createElement("li");
				const button = document.createElement("button");
				button.type = "button";
				const relationship = labels.size > 0 ? ` — ${[...labels].join(", ")}` : "";
				button.textContent = `${String(neighbor.data("label") ?? neighbor.id())} (${neighbor.id()})${relationship}`;
				button.setAttribute("aria-label", `Inspect ${button.textContent}; ${direction} relationship`);
				button.addEventListener("click", () => {
					const chooserHadFocus = document.activeElement === button;
					chooser.value = neighbor.id();
					_accessibleSelection = neighbor.id();
					inspect(neighbor.id());
					if (chooserHadFocus) chooser.focus();
				});
				item.appendChild(button);
				list.appendChild(item);
			}
		};
		fillRelations(incoming, incomingNodes, "incoming");
		fillRelations(outgoing, outgoingNodes, "outgoing");
	};

	const visibleIds = new Set(cy.nodes(":visible").map((node) => node.id()));
	const updateChoices = () => {
		const previous = chooser.value || _accessibleSelection;
		chooser.replaceChildren();
		cy.nodes(":visible").forEach((node) => {
			const option = document.createElement("option");
			option.value = node.id();
			option.textContent = `${String(node.data("label") ?? node.id())} (${node.id()})`;
			chooser.appendChild(option);
		});
		const selected = cy.$id(previous);
		const firstVisible = cy.nodes(":visible").first();
		chooser.value = !selected.empty() && selected.visible()
			? previous
			: firstVisible.empty() ? "" : firstVisible.id();
		_accessibleSelection = chooser.value;
		if (chooser.value) inspect(chooser.value);
		else {
			_accessibleSelection = "";
			details.replaceChildren();
			incoming.replaceChildren();
			outgoing.replaceChildren();
			openLocation.hidden = true;
			openLocation.onclick = null;
		}
	};
	chooser.onchange = () => inspect(chooser.value);
	cy.on("style", "node", (event) => {
		const node = event.target as cytoscape.NodeSingular;
		const visible = node.visible();
		if (visible === visibleIds.has(node.id())) return;
		if (visible) visibleIds.add(node.id());
		else visibleIds.delete(node.id());
		updateChoices();
	});
	cy.on("add remove", "node", () => {
		visibleIds.clear();
		cy.nodes(":visible").forEach((node) => {
			visibleIds.add(node.id());
		});
		updateChoices();
	});
	updateChoices();
}

function tech(
	data: techNode[],
	edges: Array<EdgeInput>,
	settings: settings,
	json?: CytoscapeJson,
	receivedAt?: number,
) {
	const importingJson = json !== undefined;
	const cy = initCytoscape(settings);

	try {
		const layer = cy.cyCanvas({ zIndex: 1, pixelRatio: "auto" });
		const canvas = layer.getCanvas();
		const ctx = canvas.getContext("2d")!;

		if (!importingJson) {
			populateGraph(cy, data, edges);
		} else {
			cy.json(json);
		}
		cy.style(style);
		_themeObserver = new MutationObserver(() => cy.style().update());
		_themeObserver.observe(htmlEl, {
			attributes: true,
			attributeFilter: ["style"],
		});

		setupTooltips(cy);
		setupAccessibleGraph(cy);

		if (!importingJson) {
			runLayout(cy, receivedAt);
		}

		setupInteraction(cy, layer, ctx);
	} catch (error) {
		// An import that Cytoscape rejects must not leave a partial graph behind.
		disposeCytoscape();
		_accessibleSelection = "";
		throw error;
	}
}

function goToNode(location: unknown) {
	if (!isGraphLocation(location)) {
		return;
	}
	const uri = location.filename;
	const line = location.line;
	const column = location.column;
	vscode.postMessage({
		command: "goToFile",
		uri: uri,
		line: line,
		column: column,
	});
}

function reportUnavailableExport(kind: "an image" | "a JSON file") {
	vscode.postMessage({
		command: "showError",
		message: `CWTools: no graph is available to export as ${kind}.`,
	});
}

function reportLayoutError(error: unknown) {
	const detail = error instanceof Error ? error.message : String(error);
	vscode.postMessage({
		command: "showError",
		message: `CWTools: couldn't lay out graph: ${detail}.`,
	});
}

// The part of Cytoscape's canvas renderer that an export needs.
interface CanvasRenderer {
	getCachedZSortedEles(): ArrayLike<cytoscape.SingularElementReturnValue>;
	drawElements(
		ctx: OffscreenCanvasRenderingContext2D,
		elements: ArrayLike<cytoscape.SingularElementReturnValue>,
	): void;
}

function imageScale(width: number, height: number): number {
	return Math.min(
		IMAGE_SCALE,
		IMAGE_MAX_SIDE / Math.max(width, height),
		Math.sqrt(IMAGE_MAX_PIXELS / (width * height)),
	);
}

function reportImageExportError(error: unknown) {
	const detail = error instanceof Error ? error.message : String(error);
	vscode.postMessage({
		command: "showError",
		message: `CWTools: couldn't export graph image: ${detail}.`,
	});
}

export async function exportImage() {
	const cy = _cy;
	if (!cy) {
		reportUnavailableExport("an image");
		return;
	}

	// The shadows of the outer nodes reach past the box.
	const box = cy.elements().boundingBox({});
	const width = box.w + 2 * SHADOW_BLUR;
	const height = box.h + 2 * SHADOW_BLUR;
	const scale = imageScale(width, height);
	const canvas = new OffscreenCanvas(Math.ceil(width * scale), Math.ceil(height * scale));
	const ctx = canvas.getContext("2d");
	if (!ctx) throw new Error("couldn't create an export canvas context");
	ctx.scale(scale, scale);
	ctx.translate(SHADOW_BLUR - box.x1, SHADOW_BLUR - box.y1);

	// What Cytoscape's own full PNG export draws. Its public renderTo() uses the
	// current viewport, which can omit off-screen elements, and png() encodes.
	const renderer = (cy as cytoscape.Core & { renderer(): CanvasRenderer }).renderer();
	ctx.save();
	renderer.drawElements(ctx, renderer.getCachedZSortedEles());
	ctx.restore();
	drawExtra(cy.nodes(), ctx, scale);
	const image = await blobToDataURL(await canvas.convertToBlob({ type: "image/png" }));
	vscode.postMessage({
		command: "saveImage",
		image: image.substring(image.indexOf(",") + 1),
	});
}

async function blobToDataURL(blob: Blob): Promise<string> {
	return await new Promise<string>((resolve, reject) => {
		const reader = new FileReader();
		reader.onloadend = () => resolve(reader.result as string);
		reader.onerror = () =>
			reject(
				reader.error
					? new Error(reader.error.message)
					: new Error("failed to read blob"),
			);
		reader.readAsDataURL(blob);
	});
}

export function exportJson() {
	const cy = _cy;
	if (!cy) {
		reportUnavailableExport("a JSON file");
		return;
	}

	const json = JSON.stringify(cy.json());
	vscode.postMessage({ command: "saveJson", json: json });
}

interface techNode {
	name: string;
	references: Array<GraphReference>;
	id: string;
	location: GraphLocation;
	isPrimary: boolean;
	details?: Array<GraphNodeDetail>;
	entityTypeDisplayName?: string;
	abbreviation?: string;
	entityType: string;
}
interface settings {
	wheelSensitivity: number;
	/** Time each layout run and post it to the host. */
	profiling?: boolean;
}
interface EdgeInput {
	source: string;
	target: string;
	label: string;
}

export function go(
	nodesJ: Array<techNode>,
	settings: settings,
	receivedAt?: number,
) {
	const seen = new Set<string>();
	const edgesfin: EdgeInput[] = [];
	for (const a of nodesJ) {
		// Defaulted, not assumed: an older server that omits `references` would
		// otherwise throw here and take the whole render down.
		for (const b of a.references ?? []) {
			const source = b.isOutgoing ? a.id : b.key;
			const target = b.isOutgoing ? b.key : a.id;
			const label = b.label ?? "";
			// NUL cannot occur in a script id or a localised label, so a plain
			// delimiter is unambiguous here without paying for JSON.stringify.
			const key = `${source}\0${target}\0${label}`;
			if (!seen.has(key)) {
				seen.add(key);
				edgesfin.push({ source, target, label });
			}
		}
	}
	tech(nodesJ, edgesfin, settings, undefined, receivedAt);
}

type InboundMessage =
	| {
			command: "go";
			data: techNode[];
			settings: settings;
			persist?: GraphPanelState;
			notice?: string;
	  }
	| { command: "exportImage" }
	| { command: "exportJson" }
	| {
			command: "importJson";
			settings: settings;
			json: string;
			persist?: GraphPanelState;
	  }
	| { command: "checkCytoscapeRendered"; id: number };

// Persist where the graph's data came from, so the window-reload serializer
// can re-request it. Only the request parameters are kept, not the data.
function persistState(state: GraphPanelState | undefined) {
	if (state) {
		vscode.setState(state);
	}
}

window.addEventListener("message", (event) => {
	const message = event.data as InboundMessage; // The JSON data our extension sent
	switch (message.command) {
		case "go": {
			const receivedAt =
				message.settings.profiling === true ? performance.now() : undefined;
			const banner = document.getElementById("graph-notice");
			if (banner) {
				banner.textContent = message.notice ?? "";
				banner.hidden = !message.notice;
			}
			go(message.data, message.settings, receivedAt);
			persistState(message.persist);
			break;
		}
		case "exportImage":
			void exportImage().catch(reportImageExportError);
			break;
		case "exportJson":
			exportJson();
			break;
		case "importJson":
			try {
				const json: unknown = JSON.parse(message.json);
				if (!isCytoscapeJson(json)) {
					throw new Error("invalid Cytoscape graph JSON");
				}
				validateImportedMetadata(json);
				const banner = document.getElementById("graph-notice");
				if (banner) {
					banner.textContent = "";
					banner.hidden = true;
				}
				tech([], [], message.settings, json);
				persistState(message.persist);
			} catch (error) {
				// Parse and validate before replacing a current graph. A Cytoscape
				// failure after that still disposes the partial replacement in tech.
				reportImportError(message.persist?.fileName,
					error instanceof GraphMetadataError ? error.message : undefined);
			}
			break;
		case "checkCytoscapeRendered": // Check if cytoscape is initialized and has rendered elements
			{
				const rendered =
					(!_pendingGraphLayout || _pendingGraphLayout.timedOut === true) &&
					_cy !== undefined &&
					_cy.elements().length > 0 &&
					document.getElementById("cy") !== null;
				vscode.postMessage({
					command: "cytoscapeRenderedResult",
					rendered: rendered,
					id: message.id,
				});
				break;
			}
	}
});

vscode.postMessage({ command: "ready" });
