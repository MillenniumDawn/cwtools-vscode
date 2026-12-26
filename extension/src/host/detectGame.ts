import * as os from "os";
import * as path from "path";
import type { WorkspaceFolder } from "vscode";
import { workspace, RelativePattern } from "vscode";
import { access } from "fs/promises";
import { detectFromFolder } from "./engine";
import { existAndIsExe } from "./executable";
import { GAMES } from "./games";

const isWin = os.platform() === "win32";

// The index in GAMES of the game whose executable name starts the file's name, or
// -1. Case-insensitive, since a case-insensitive search can return a spelling it
// was not asked for.
function gameOfExe(file: string): number {
	const name = path.basename(file).toLowerCase();
	return GAMES.findIndex((game) => name.startsWith(game.exeName));
}

// One workspace search for every game's executable: each findFiles call is a
// separate walk of the workspace. Returns the index in GAMES of the last game
// with a valid executable, or -1.
async function findLastGameWithExe(root: WorkspaceFolder): Promise<number> {
	const names = GAMES.flatMap(({ exeName }) => [exeName, exeName.toUpperCase()]);
	const ext = isWin ? "*.exe" : "*";
	const pattern = `{${names.map((name) => name + ext).join(",")}}`;
	const files = await workspace.findFiles(new RelativePattern(root, pattern));
	const found = await Promise.all(
		files.map(async ({ fsPath }) =>
			(await existAndIsExe(fsPath)) ? gameOfExe(fsPath) : -1,
		),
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
