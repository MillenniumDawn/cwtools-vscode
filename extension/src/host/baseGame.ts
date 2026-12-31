import * as os from "os";
import * as path from "path";
import { access, readFile, readdir } from "fs/promises";
import type { GameDef } from "./games";

// Steam writes each library as a quoted `"path"` line with `\\` and `\"` escapes.
const LIBRARY_PATH = /^\s*"path"\s+"((?:[^"\\]|\\.)*)"/gm;

function steamRoots(): string[] {
	const home = os.homedir();
	switch (process.platform) {
		case "win32":
			return ["C:\\Program Files (x86)\\Steam", "C:\\Program Files\\Steam"];
		case "darwin":
			return [path.join(home, "Library", "Application Support", "Steam")];
		default:
			return [
				path.join(home, ".steam", "steam"),
				path.join(home, ".local", "share", "Steam"),
				path.join(home, ".var", "app", "com.valvesoftware.Steam", ".local", "share", "Steam"),
			];
	}
}

export function parseSteamLibraryFolders(text: string): string[] {
	return Array.from(text.matchAll(LIBRARY_PATH), (match) =>
		match[1].replace(/\\([\\"])/g, "$1"),
	);
}

export async function findVanillaInstallations(
	game: GameDef,
	roots: readonly string[] = steamRoots(),
): Promise<string[]> {
	const found = new Set<string>();
	for (const root of roots) {
		const vdf = await readFile(
			path.join(root, "steamapps", "libraryfolders.vdf"),
			"utf8",
		).catch(() => "");
		for (const library of parseSteamLibraryFolders(vdf)) {
			const common = path.join(library, "steamapps", "common");
			const names = await readdir(common).catch(() => []);
			for (const name of names) {
				if (game.vanillaFolders.includes(name.toLowerCase())) {
					found.add(path.join(common, name));
				}
			}
		}
	}
	return [...found];
}

// Whether `folder` is the game's own, and not one inside or around it.
export async function holdsGame(folder: string, game: GameDef): Promise<boolean> {
	return access(path.join(folder, game.contentHint)).then(
		() => true,
		() => false,
	);
}
