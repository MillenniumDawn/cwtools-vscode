import * as os from "os";
import * as path from "path";
import type { WorkspaceFolder } from "vscode";
import { workspace, RelativePattern } from "vscode";
import { access } from "fs/promises";
import { detectFromFolder } from "./engine";
import { existAndIsExe } from "./executable";
import { GAMES } from "./games";
import type { GameDef } from "./games";

const isWin = os.platform() === "win32";

// Where a game's executable may sit under the root, as path heads: the
// binaries/ prefix where the game uses one, then each spelling of its name.
function exeHeads({ exeName, binariesPrefix }: GameDef): string[] {
	const prefix = binariesPrefix ? "binaries/" : "";
	return [...new Set([exeName, exeName.toUpperCase(), exeName.toLowerCase()])].map(
		(name) => `${prefix}${name}`,
	);
}

// The last game in GAMES whose head starts the hit, as the per-game searches
// resolved overlaps. Case-insensitive, since a case-insensitive search can
// return a spelling the heads lack. The glob `<head>*` keeps the tail in the
// same directory.
function gameOfHit(rel: string, headsByGame: string[][]): number {
	const lower = rel.toLowerCase();
	for (let i = headsByGame.length - 1; i >= 0; i--) {
		const hit = headsByGame[i].some((head) => {
			const h = head.toLowerCase();
			return lower.startsWith(h) && !lower.slice(h.length).includes("/");
		});
		if (hit) return i;
	}
	return -1;
}

// One workspace search for every game's executable: each findFiles call is a
// separate walk of the workspace. Returns the index in GAMES of the last game
// with a valid executable, or -1.
async function findLastGameWithExe(root: WorkspaceFolder): Promise<number> {
	const headsByGame = GAMES.map(exeHeads);
	const ext = isWin ? "*.exe" : "*";
	const pattern = `{${headsByGame.flat().map((head) => head + ext).join(",")}}`;
	const files = await workspace.findFiles(new RelativePattern(root, pattern));
	const found = await Promise.all(
		files.map(async (file) => {
			if (!(await existAndIsExe(file.fsPath))) return -1;
			const rel = path.relative(root.uri.fsPath, file.fsPath).split(path.sep).join("/");
			return gameOfHit(rel, headsByGame);
		}),
	);
	return Math.max(-1, ...found);
}

async function detectLanguageId(root: WorkspaceFolder): Promise<string | null> {
	const exists = async (p: string): Promise<boolean> => {
		try {
			await access(p);
			return true;
		} catch {
			return false;
		}
	};
	return detectFromFolder(root.uri.fsPath, exists);
}

export interface GameDetection {
	languageId: string;
	source: "markers" | "executable" | "default";
}

export async function detectGameAndVanilla(
	root: WorkspaceFolder,
): Promise<GameDetection> {
	const hintedLanguageId = await detectLanguageId(root);
	// Folder and content markers are enough to classify recognized workspaces.
	// Avoid a recursive executable search during activation; scan only when the
	// workspace gives us no game hint.
	if (hintedLanguageId) return { languageId: hintedLanguageId, source: "markers" };

	const i = await findLastGameWithExe(root);
	if (i < 0) return { languageId: "paradox", source: "default" };
	return { languageId: GAMES[i].id, source: "executable" };
}
