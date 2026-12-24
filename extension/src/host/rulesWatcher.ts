import * as path from "path";
import type { Disposable, FileSystemWatcher } from "vscode";
import { RelativePattern, Uri, workspace } from "vscode";
import { State } from "vscode-languageclient/node";
import type { FileChangeType, FileEvent } from "vscode-languageclient/node";
import { logError, logInfo } from "./logger";
import { CWT_WATCH_GLOB, WatchedFileChanges } from "./watchedFiles";

export interface RulesWatcherActions {
	readonly reloadRules: () => Promise<unknown>;
	readonly forwardChanges: (changes: FileEvent[]) => Promise<unknown>;
	/** Runs before the new folder is watched. */
	readonly cacheChanged: (rulesCache: string) => void;
}

export interface RulesWatcher extends Disposable {
	readonly rulesCache: string;
	/** False once disposed or once another folder is selected. */
	isSelected(rulesCache: string): boolean;
	install(): void;
	changeCache(rulesCache: string): void;
	/** Stops watching. The returned function resumes, unless suspended or disposed. */
	pause(): () => void;
	clientStateChanged(state: State): void;
}

/** Owns the watcher on the selected rules folder and its pending debounces. */
export function createRulesWatcher(
	initialRulesCache: string,
	actions: RulesWatcherActions,
): RulesWatcher {
	let currentRulesCache = initialRulesCache;
	let fileWatcher: FileSystemWatcher | undefined;
	let subscriptions: Disposable[] = [];
	let reloadTimer: ReturnType<typeof setTimeout> | undefined;
	let changesTimer: ReturnType<typeof setTimeout> | undefined;
	const pendingChanges = new WatchedFileChanges();
	let disposed = false;
	let suspended = false;

	const uninstall = () => {
		clearTimeout(reloadTimer);
		clearTimeout(changesTimer);
		pendingChanges.drain();
		for (const subscription of subscriptions) {
			subscription.dispose();
		}
		subscriptions = [];
		fileWatcher?.dispose();
		fileWatcher = undefined;
	};
	const autoReload = () =>
		workspace.getConfiguration("cwtools").get<boolean>("rules.autoReload") !== false;
	const scheduleReload = () => {
		if (!autoReload()) return;
		clearTimeout(reloadTimer);
		reloadTimer = setTimeout(() => {
			if (disposed || !autoReload()) return;
			actions
				.reloadRules()
				.catch((err: unknown) => logError("Automatic rules reload failed", err));
		}, 500);
	};
	// Returns whether this call installed a watcher.
	const install = (): boolean => {
		if (disposed || suspended || subscriptions.length > 0) return false;
		if (workspace.getWorkspaceFolder(Uri.file(currentRulesCache))) {
			// The server's own watcher forwards .cwt edits; this one only reloads rules for a workspace cache.
			const watcher = workspace.createFileSystemWatcher(CWT_WATCH_GLOB);
			fileWatcher = watcher;
			const reloadSelectedRules = (uri: Uri) => {
				const relative = path.relative(currentRulesCache, uri.fsPath);
				if (
					relative === ".." ||
					relative.startsWith(`..${path.sep}`) ||
					path.isAbsolute(relative)
				)
					return;
				scheduleReload();
			};
			subscriptions = [
				watcher.onDidCreate(reloadSelectedRules),
				watcher.onDidChange(reloadSelectedRules),
				watcher.onDidDelete(reloadSelectedRules),
			];
			return true;
		}
		const watcherPath = currentRulesCache;
		const watcher = workspace.createFileSystemWatcher(
			new RelativePattern(Uri.file(watcherPath), "**/*.cwt"),
		);
		fileWatcher = watcher;
		const isStale = () =>
			disposed ||
			suspended ||
			fileWatcher !== watcher ||
			currentRulesCache !== watcherPath;
		const watchRulesFileChange = (uri: Uri, type: FileChangeType) => {
			if (isStale()) return;
			pendingChanges.append({ uri: uri.toString(), type });
			clearTimeout(changesTimer);
			changesTimer = setTimeout(() => {
				const changes = pendingChanges.drain();
				if (isStale()) return;
				actions
					.forwardChanges(changes)
					.catch((err: unknown) =>
						logError("Failed to forward rules-file changes to the server", err),
					);
			}, 500);
			scheduleReload();
		};
		subscriptions = [
			watcher.onDidCreate((uri) => watchRulesFileChange(uri, 1)),
			watcher.onDidChange((uri) => watchRulesFileChange(uri, 2)),
			watcher.onDidDelete((uri) => watchRulesFileChange(uri, 3)),
		];
		return true;
	};

	return {
		get rulesCache() {
			return currentRulesCache;
		},
		isSelected: (rulesCache) => !disposed && rulesCache === currentRulesCache,
		install,
		changeCache(rulesCache) {
			if (rulesCache === currentRulesCache) return;
			uninstall();
			currentRulesCache = rulesCache;
			actions.cacheChanged(rulesCache);
			if (install()) {
				logInfo(`Watching rules in ${rulesCache}`);
			}
		},
		pause() {
			uninstall();
			return install;
		},
		clientStateChanged(state) {
			// A failed start ends in StartFailed and never reaches Stopped.
			if (state === State.Stopped || state === State.StartFailed) {
				suspended = true;
				uninstall();
			} else if (state === State.Starting) {
				suspended = false;
				install();
			}
		},
		dispose() {
			disposed = true;
			uninstall();
		},
	};
}
