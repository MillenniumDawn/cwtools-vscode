import * as os from "os";
import * as path from "path";
import { spawn } from "child_process";
import type { ExtensionContext } from "vscode";
import { existsSync as fsExistsSync, statSync } from "fs";
import { logInfo, logWarn, logError } from "./logger";
import { GAMES } from "./games";
import type { GameDef, RulesRepo } from "./games";

export { LANGUAGE_REPOS } from "./games";
export type { RulesRepo } from "./games";

// Raised when `git` is not on PATH (Node spawns it as "git", and a missing
// executable surfaces as an ENOENT error event). Translated here so callers
// can tell missing-git apart from a real fetch failure and message accordingly.
export class GitNotFoundError extends Error {
	constructor() {
		super("git was not found on your PATH; install Git or add it to PATH");
		this.name = "GitNotFoundError";
	}
}

function isSpawnNotFound(e: unknown): boolean {
	return (
		typeof e === "object" &&
		e !== null &&
		(e as { code?: unknown }).code === "ENOENT"
	);
}

// The folder names of a path, lowercased, innermost first.
function foldersOf(root: string): string[] {
	return root.toLowerCase().split(/[\\/]+/).filter(Boolean).reverse();
}

function gameNamedBy(folder: string): GameDef | undefined {
	return GAMES.find((game) => game.folderHint.test(folder));
}

// Whether a mod lies where the launcher keeps the mods of a game without rules
// here, such as Paradox Interactive/Crusader Kings III/mod/my_mod.
export function isOtherGamesMod(root: string): boolean {
	const [, mod, game, launcher] = foldersOf(root);
	return (
		launcher === "paradox interactive" && mod === "mod" && !gameNamedBy(game)
	);
}

export async function detectFromFolder(
	root: string,
	fileExists: (p: string) => boolean | Promise<boolean>,
): Promise<string | null> {
	// Inspect only the fixed set of content markers, never the whole tree.
	// Content is stronger than names; mixed trees use GAMES order.
	for (const { contentHint, moreContentHints, id } of GAMES) {
		for (const hint of [contentHint, ...moreContentHints]) {
			if (await fileExists(path.join(root, hint))) return id;
		}
	}
	// The root name is relevant. Ancestors count only in the conventional
	// <game>/mod/<mod> layout, with an exact game folder name. That exact game
	// beats a keyword in the mod's own name.
	const [name = "", mod, game] = foldersOf(root);
	const layoutGame =
		mod === "mod"
			? GAMES.find(({ vanillaFolders }) => vanillaFolders.includes(game))
			: undefined;
	return (layoutGame ?? gameNamedBy(name))?.id ?? null;
}

function serverPlatformDir(): string {
	switch (os.platform()) {
		case "win32":
			return "win-x64";
		case "darwin":
			return os.arch() === "arm64" ? "osx-arm64" : "osx-x64";
		default:
			return os.arch() === "arm64" ? "linux-arm64" : "linux-x64";
	}
}

export function serverExe(
	context: ExtensionContext,
	exists: (p: string) => boolean = fsExistsSync,
): string | undefined {
	const isWin = os.platform() === "win32";
	const platform = serverPlatformDir();
	const exe = isWin ? "cwtools-server.exe" : "cwtools-server";
	// Dev and single-platform builds drop the binary straight in
	// cwtools-server/; the packaged multi-platform vsix nests one binary per
	// platform subdir. Check the flat layout first, then the per-platform one.
	const candidates = [
		path.join("bin", "server", "cwtools-server", exe),
		path.join("bin", "server", "cwtools-server", platform, exe),
	];
	for (const rel of candidates) {
		const full = context.asAbsolutePath(rel);
		if (exists(full)) return full;
	}
	return undefined;
}

export interface ResolveRulesFolderOpts {
	workspaceRoot?: string;
	platform?: NodeJS.Platform;
	home?: string;
	env?: Record<string, string | undefined>;
	isDirectory?: (p: string) => boolean;
}

export interface ResolvedRulesFolder {
	path: string | undefined;
	existed: boolean;
}

/**
 * Resolve the user's `cwtools.rules_folder` setting to a usable on-disk path.
 *
 * The raw setting value is tried first and, if it is a directory, returned
 * UNCHANGED — so every configuration that works today short-circuits before any
 * normalization runs.  Only when the raw value is not a directory do we try
 * progressively normalized candidates (trim/unquote, ~, env vars, separator
 * normalization, workspace-relative).  Separator/`%VAR%` handling is gated on
 * win32 because a backslash is a legal filename char on Linux.
 *
 * Returns the first candidate that is a directory. If none is usable, returns a
 * best-effort normalized path with `existed:false` so the caller can report
 * what it tried.
 */
export function resolveRulesFolder(
	raw: string | undefined,
	opts: ResolveRulesFolderOpts = {},
): ResolvedRulesFolder {
	const isDirectory =
		opts.isDirectory ??
		((candidate: string) => {
			try {
				return statSync(candidate).isDirectory();
			} catch {
				return false;
			}
		});
	const platform = opts.platform ?? os.platform();
	const isWin = platform === "win32";
	const home = opts.home ?? os.homedir();
	const env = opts.env ?? process.env;
	const p = isWin ? path.win32 : path.posix;

	if (raw === undefined || raw.trim() === "") {
		return { path: undefined, existed: false };
	}

	// (a) raw value as-is — regression-safe first try.
	if (isDirectory(raw)) return { path: raw, existed: true };

	const candidates: string[] = [];
	const add = (c: string) => {
		if (c && !candidates.includes(c)) candidates.push(c);
	};

	// (b) trimmed + surrounding quotes stripped.
	let value = raw
		.trim()
		.replace(/^["']+|["']+$/g, "")
		.trim();
	add(value);

	// (c) ~ / home expansion.
	if (value === "~") {
		value = home;
	} else if (value.startsWith("~/") || (isWin && value.startsWith("~\\"))) {
		value = path.join(home, value.slice(2));
	}
	add(value);

	// (d) env var expansion (%VAR% on win32, $VAR / ${VAR} elsewhere).
	value = isWin
		? value.replace(/%([^%]+)%/g, (m, name: string) => env[name] ?? m)
		: value.replace(
				/\$\{([^}]+)\}|\$([A-Za-z_][A-Za-z0-9_]*)/g,
				(m, braced: string, bare: string) => env[braced ?? bare] ?? m,
			);
	add(value);

	// (e) separator normalization (win32 accepts backslashes natively).
	const normalized = p.normalize(value);
	add(normalized);

	// (f) workspace-relative resolution.
	if (opts.workspaceRoot && !p.isAbsolute(normalized)) {
		add(p.resolve(opts.workspaceRoot, normalized));
	}

	for (const c of candidates) {
		if (isDirectory(c)) return { path: c, existed: true };
	}

	// No directory matched; hand back the best-effort normalized form so the caller
	// can name what it tried in a warning.
	return { path: candidates[candidates.length - 1] ?? value, existed: false };
}

export function runGit(
	args: string[],
	spawnFn: typeof spawn = spawn,
	timeoutMs = 60000,
): Promise<string> {
	return new Promise((resolve, reject) => {
		const git = spawnFn("git", args, { stdio: ["ignore", "pipe", "pipe"] });
		let out = "";
		let err = "";
		let settled = false;
		// Don't let a hung git (auth prompt, dead network) block activation forever.
		const timer = setTimeout(() => {
			if (settled) return;
			settled = true;
			git.kill();
			reject(new Error(`git ${args.join(" ")} timed out after ${timeoutMs}ms`));
		}, timeoutMs);
		timer.unref?.();
		git.stdout?.on("data", (d: Buffer) => {
			out += d.toString();
		});
		git.stderr?.on("data", (d: Buffer) => {
			err += d.toString();
		});
		git.on("error", (e) => {
			if (settled) return;
			settled = true;
			clearTimeout(timer);
			logError(`git ${args.join(" ")} error`, e);
			reject(isSpawnNotFound(e) ? new GitNotFoundError() : e);
		});
		git.on("close", (code, signal) => {
			if (settled) return;
			settled = true;
			clearTimeout(timer);
			const failed = code !== 0 || !!signal;
			if (out) logInfo(`git stdout: ${out.trimEnd()}`);
			// git reports fetch progress and "From <remote>" on stderr, so stderr
			// alone is not a failure; the exit code is.
			if (err) (failed ? logError : logWarn)(`git stderr: ${err.trimEnd()}`);
			if (!failed) resolve(out);
			else
				reject(
					new Error(
						`git exited with code ${code} (signal: ${signal || "none"})`,
					),
				);
		});
	});
}

const RULES_BRANCH_TIMEOUT_MS = 10_000;

/** The newest commit of a branch, without fetching it. */
export async function rulesBranchHead(
	repo: string,
	branch: string,
): Promise<string> {
	const name = `refs/heads/${branch}`;
	const listed = await runGit(
		["ls-remote", "--", repo, name],
		undefined,
		RULES_BRANCH_TIMEOUT_MS,
	);
	// git matches the end of a name, so another ref can be listed too.
	const line = listed.split("\n").find((entry) => entry.endsWith(`\t${name}`));
	const commit = line?.split("\t")[0] ?? "";
	if (!/^[0-9a-f]{40}$/.test(commit)) {
		throw new Error(`${repo} has no branch ${branch}`);
	}
	return commit;
}

// Git commands that leave `dir` on the commit `ref`, given the commit it holds
// now (null when there's no clone yet). Empty when it already holds that one,
// which costs no fetch and no rules reload. A followed branch is resolved to its
// commit before, so what lands on disk can be checked.
export function rulesFetchCommands(
	dir: string,
	{ repo, ref }: RulesRepo,
	currentHead: string | null,
): string[][] {
	if (ref.startsWith("-")) {
		throw new Error(`invalid rules git ref '${ref}' (must not begin with '-')`);
	}
	if (repo.startsWith("-")) {
		throw new Error(
			`invalid rules git repo '${repo}' (must not begin with '-')`,
		);
	}
	if (currentHead === ref) return [];
	const commands: string[][] = [];
	if (currentHead === null) commands.push(["init", "--quiet", dir]);
	commands.push(["-C", dir, "fetch", "--depth", "1", repo, ref]);
	commands.push(["-C", dir, "checkout", "--detach", ref]);
	return commands;
}
