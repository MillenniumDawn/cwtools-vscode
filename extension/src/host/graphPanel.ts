import * as vscode from "vscode";
import * as path from "path";
import { writeFile } from "fs/promises";
import * as crypto from "crypto";
import { graphTruncationNotice, type GraphData, type GraphPanelState } from "../common/graphTypes";
import { parseGraphLayoutTiming, webviewTimings } from "./hostTimings";
import { errorMessage, logError, logWarn } from "./logger";
import { confirmOpen } from "./trustedPaths";

export enum State {
	New,
	DataReady,
	ClientReady,
	Done,
}
// `profiling` turns on the webview's layout timing for the graph it receives.
interface GraphSettings {
	wheelSensitivity: number;
	profiling: boolean;
}
type GraphMessage =
	| {
			command: "importJson";
			json: string;
			settings: GraphSettings;
			persist?: GraphPanelState;
	  }
	| {
			command: "go";
			data: GraphData;
			settings: GraphSettings;
			persist?: GraphPanelState;
			notice?: string;
	  };
type WebviewMessage =
	| { command: "goToFile"; uri: string; line: number; column: number }
	| { command: "saveImage"; image: string }
	| { command: "saveJson"; json: string }
	| { command: "showError"; message: string }
	| { command: "graphLayoutTiming" }
	| { command: "ready" }
	| { command: "cytoscapeRenderedResult"; rendered: boolean; id: number };
export class GraphPanel {
	/**
	 * Track the currently panel. Only allow a single panel to exist at a time.
	 */
	public static currentPanel: GraphPanel | undefined;
	public static readonly viewType = "cwtools-graph";
	private readonly _panel: vscode.WebviewPanel;
	private _state: State;
	private pendingMessage: GraphMessage | null = null;

	// Methods for testing
	public getState(): State {
		return this._state;
	}
	// Carries the id so a reply the webview owed an earlier check cannot answer
	// the one now in flight; the poll loop asks every 25 ms, so overlap is the
	// normal case rather than the odd one.
	private pendingRequest: {
		id: number;
		answer: (rendered: boolean) => void;
	} | null = null;
	private lastCheckId = 0;

	// Method to check if cytoscape has rendered elements
	public async checkCytoscapeRendered() {
		// Settle any in-flight check before replacing it, so it isn't orphaned.
		this.pendingRequest?.answer(false);
		const id = ++this.lastCheckId;
		let answer!: (rendered: boolean) => void;
		const reply = new Promise<boolean>((resolve) => {
			answer = resolve;
		});
		this.pendingRequest = { id, answer };
		this._panel.webview.postMessage({ command: "checkCytoscapeRendered", id });
		// A webview that hasn't attached its listener yet drops the message and
		// never replies; answer not-rendered instead so a poller can ask again.
		const noReply = setTimeout(() => {
			if (this.pendingRequest?.id === id) {
				this.pendingRequest = null;
			}
			answer(false);
		}, 1_000);
		try {
			return await reply;
		} finally {
			clearTimeout(noReply);
		}
	}

	private _disposed = false;
	private _disposables: vscode.Disposable[] = [];
	private readonly _webviewRootPath: string;

	public static create(extensionPath: string) {
		const column = vscode.window.activeTextEditor
			? vscode.window.activeTextEditor.viewColumn
			: undefined;

		if (GraphPanel.currentPanel) {
			GraphPanel.currentPanel._panel.reveal(column);
			return;
		}
		const panel = vscode.window.createWebviewPanel(
			GraphPanel.viewType,
			"Graph",
			column || vscode.ViewColumn.One,
			{
				// Enable javascript in the webview
				enableScripts: true,
				retainContextWhenHidden: true,

				// And restric the webview to only loading content from our extension's `media` directory.
				localResourceRoots: [
					vscode.Uri.file(this._webviewRootPathFor(extensionPath)),
				],
			},
		);
		GraphPanel.currentPanel = new GraphPanel(extensionPath, panel);
	}

	/**
	 * Rebuild a GraphPanel around a webview panel revived by the window-reload
	 * serializer. The revived panel's html is empty, so the constructor sets it
	 * and re-wires every handler, same as a fresh panel.
	 */
	public static restore(
		extensionPath: string,
		panel: vscode.WebviewPanel,
	): GraphPanel {
		GraphPanel.currentPanel?.dispose();
		const revived = new GraphPanel(extensionPath, panel);
		GraphPanel.currentPanel = revived;
		return revived;
	}

	private static _webviewRootPathFor(extensionPath: string) {
		return path.join(extensionPath, "bin/client/webview");
	}

	private constructor(extensionPath: string, panel: vscode.WebviewPanel) {
		this._webviewRootPath = GraphPanel._webviewRootPathFor(extensionPath);
		this._state = State.New;
		this._panel = panel;

		// Set the webview's initial html content
		this._panel.webview.html = this._getHtmlForWebview();

		// Listen for when the panel is disposed
		// This happens when the user closes the panel or when the panel is closed programatically
		this._panel.onDidDispose(() => this.dispose(), null, this._disposables);

		// Handle messages from the webview
		this._disposables.push(
			this._panel.webview.onDidReceiveMessage(
				(message: WebviewMessage) => this.handleWebviewMessage(message),
				null,
				this._disposables,
			),
		);

		// Handle state change
		this._disposables.push(
			this._panel.onDidChangeViewState(
				(e) => {
					vscode.commands.executeCommand(
						"setContext",
						"cwtoolsWebview",
						e.webviewPanel.active,
					);
				},
				null,
				this._disposables,
			),
		);

		// Set up commands
		this._disposables.push(
			vscode.commands.registerCommand("cwtools.saveGraphImage", () => {
				this._panel.webview.postMessage({ command: "exportImage" });
			}),
		);
		this._disposables.push(
			vscode.commands.registerCommand("cwtools.saveGraphJson", () => {
				this._panel.webview.postMessage({ command: "exportJson" });
			}),
		);

		vscode.commands.executeCommand("setContext", "cwtoolsWebview", true);
	}

	private async handleWebviewMessage(message: WebviewMessage): Promise<void> {
		try {
			switch (message.command) {
				case "goToFile": {
					// A relative string would be silently rooted by Uri.file,
					// so it never reaches the containment check below.
					if (!path.isAbsolute(message.uri)) {
						logWarn(
							`Refusing to open ${message.uri}: not an absolute file path.`,
						);
						return;
					}
					const uri = vscode.Uri.file(message.uri);
					if (!(await confirmOpen(uri))) {
						return;
					}
					// GraphLocation is 1-based, vscode.Range is 0-based.
					// Clamped so a defensive 0 can't go negative.
					const line = Math.max(0, message.line - 1);
					const column = Math.max(0, message.column - 1);
					const selection = new vscode.Range(line, column, line, column);
					const texteditor = await vscode.window.showTextDocument(uri, { selection });
					texteditor.revealRange(selection, vscode.TextEditorRevealType.AtTop);
					return;
				}
				case "saveImage": {
					const image = message.image;
					const dest = await vscode.window.showSaveDialog({
						filters: { Image: ["png"] },
					});
					if (dest) {
						await writeFile(dest.fsPath, image, "base64");
					}
					return;
				}
				case "saveJson": {
					const json = message.json;
					const dest = await vscode.window.showSaveDialog({
						filters: { Json: ["json"] },
					});
					if (dest) {
						await writeFile(dest.fsPath, json, "utf-8");
					}
					return;
				}
				case "showError":
					vscode.window.showErrorMessage(message.message);
					return;
				case "graphLayoutTiming": {
					const timing = parseGraphLayoutTiming(message);
					if (timing) {
						webviewTimings.record(timing);
					} else {
						logWarn("Ignoring a graph layout timing with out-of-range fields.");
					}
					return;
				}
				case "ready":
					if (this._state === State.DataReady) {
						this._state = State.Done;
						this.flushPendingMessage();
					} else {
						this._state = State.ClientReady;
					}
					return;
				case "cytoscapeRenderedResult": {
					const pending = this.pendingRequest;
					if (pending?.id === message.id) {
						this.pendingRequest = null;
						pending.answer(message.rendered);
					}
					return;
				}
			}
		} catch (error) {
			logError("graph webview message handler failed", error);
			if (
				(message.command === "saveImage" || message.command === "saveJson") &&
				!(error instanceof vscode.CancellationError)
			) {
				void vscode.window.showErrorMessage(
					vscode.l10n.t("CWTools: failed to save graph: {0}", errorMessage(error)),
				);
			}
		}
	}

	public initialiseGraph(
		data: string | GraphData,
		wheelSensitivity: number,
		persist?: GraphPanelState,
	) {
		const settings: GraphSettings = {
			wheelSensitivity: wheelSensitivity,
			profiling:
				vscode.workspace.getConfiguration("cwtools").get<boolean>("profiling") ===
				true,
		};
		const msg: GraphMessage =
			typeof data === "string"
				? { command: "importJson", json: data, settings, persist }
			: {
					command: "go",
					data,
					settings,
					persist,
					notice: graphTruncationNotice(data),
				};

		if (this._state === State.Done) {
			this._panel.webview.postMessage(msg);
			return;
		}

		this.pendingMessage = msg;
		if (this._state === State.ClientReady) {
			this._state = State.Done;
			this.flushPendingMessage();
		} else {
			this._state = State.DataReady;
		}
	}

	private flushPendingMessage() {
		if (this.pendingMessage) {
			this._panel.webview.postMessage(this.pendingMessage);
			this.pendingMessage = null;
		}
	}

	public dispose() {
		// onDidDispose calls back in here when the panel closes, so guard against
		// a double pass.
		if (this._disposed) {
			return;
		}
		this._disposed = true;
		vscode.commands.executeCommand("setContext", "cwtoolsWebview", false);

		// Clean up our resources
		this._panel.dispose();

		while (this._disposables.length) {
			const x = this._disposables.pop();
			if (x) {
				x.dispose();
			}
		}
		GraphPanel.currentPanel = undefined;
	}

	private _getHtmlForWebview() {
		const scriptUri = this._panel.webview.asWebviewUri(
			vscode.Uri.file(path.join(this._webviewRootPath, "graph.js")),
		);
		const styleUri = this._panel.webview.asWebviewUri(
			vscode.Uri.file(path.join(this._webviewRootPath, "site.css")),
		);
		const graphStyleUri = this._panel.webview.asWebviewUri(
			vscode.Uri.file(path.join(this._webviewRootPath, "graph.css")),
		);

		const nonce = this.getNonce();
		// cspSource, not the pre-1.55 `vscode-resource:` scheme: asWebviewUri now
		// returns an https://…vscode-cdn.net origin, which that scheme does not
		// cover, so the webview styles were blocked and #cy lost its flex sizing.
		const cspSource = this._panel.webview.cspSource;
		return `
        <!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
   <meta http-equiv="Content-Security-Policy" content="default-src 'nonce-${nonce}'; img-src ${cspSource} data:; script-src 'nonce-${nonce}' 'strict-dynamic'; base-uri 'self'; object-src 'none'; worker-src blob:; form-action 'none'; style-src ${cspSource} 'unsafe-inline'">
           <link href="${styleUri.toString()}" rel="stylesheet" type="text/css" nonce="${nonce}" />
           <link href="${graphStyleUri.toString()}" rel="stylesheet" type="text/css" nonce="${nonce}" />
    </head>
<body>
    <div class="vbox viewport body-content">
        <div id="graph-notice" role="status" hidden></div>

        <section class="graph-accessible" aria-label="Graph navigation">
            <label for="graph-node">Choose a graph node</label>
            <select id="graph-node"></select>
            <div id="graph-node-details" aria-live="polite"></div>
            <button id="graph-open-location" type="button" hidden>Open node location</button>
            <div class="graph-relations">
                <section><h2>Incoming relationships</h2><ul id="graph-incoming"></ul></section>
                <section><h2>Outgoing relationships</h2><ul id="graph-outgoing"></ul></section>
            </div>
        </section>

        <div class="hbox cy-container">
    <div class="cy-row" id="cy"></div>
</div>

         <script src="${scriptUri.toString()}" nonce="${nonce}"></script>
</div>
</body>
</html>
`;
	}
	private getNonce() {
		// CSP nonce: use a CSPRNG, not Math.random(). hex keeps it 32 chars.
		return crypto.randomBytes(16).toString("hex");
	}
}
