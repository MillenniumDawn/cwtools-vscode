import { beforeEach, suite, test, vi } from "vitest";
import * as assert from "assert";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";

const mocks = vi.hoisted(() => ({
	findFiles: vi.fn(),
	existAndIsExe: vi.fn(),
}));

vi.mock("vscode", () => ({
	workspace: {
		findFiles: mocks.findFiles,
	},
	RelativePattern: class RelativePattern {
		constructor(
			public readonly root: unknown,
			public readonly pattern: string,
		) {}
	},
	window: {
		createOutputChannel: () => ({ appendLine: vi.fn() }),
	},
}));

vi.mock("../../src/host/executable", () => ({
	existAndIsExe: mocks.existAndIsExe,
}));

import { detectGameAndVanilla } from "../../src/host/detectGame";

suite("detectGameAndVanilla", () => {
	const root = {
		uri: { fsPath: "/opaque-cwtools-workspace" },
		name: "opaque-cwtools-workspace",
		index: 0,
	} as never;

	beforeEach(() => {
		mocks.findFiles.mockReset();
		mocks.existAndIsExe.mockReset();
		mocks.findFiles.mockResolvedValue([{ fsPath: "/opaque-cwtools-workspace/hoi4" }]);
		mocks.existAndIsExe.mockResolvedValue(true);
	});

	test("pins generic detection to the discovered game executable", async () => {
		assert.deepStrictEqual(await detectGameAndVanilla(root), {
			languageId: "hoi4",
			source: "executable",
		});
		assert.strictEqual(mocks.findFiles.mock.calls.length, 1);
	});

	test("one search covers every game's spellings, binaries prefix and platform extension", async () => {
		mocks.findFiles.mockResolvedValue([]);
		await detectGameAndVanilla(root);
		const [[{ pattern }]] = mocks.findFiles.mock.calls as unknown as Array<[{ pattern: string }]>;
		const isWin = os.platform() === "win32";
		const ext = isWin ? "*.exe" : "*";
		const expected = [
			"stellaris", "STELLARIS", "hoi4", "HOI4", "binaries/eu5", "binaries/EU5", "eu4", "EU4",
			"binaries/ck3", "binaries/CK3", "CK2", "ck2", "binaries/victoria3", "binaries/VICTORIA3",
			"v2game", "V2GAME", "binaries/imperator", "binaries/IMPERATOR",
		].map((head) => head + ext);
		assert.strictEqual(pattern, `{${expected.join(",")}}`);
	});

	test("the last game in table order with a valid executable wins", async () => {
		mocks.findFiles.mockResolvedValue([
			{ fsPath: path.join("/opaque-cwtools-workspace", "binaries", "imperator") },
			{ fsPath: path.join("/opaque-cwtools-workspace", "hoi4") },
			{ fsPath: path.join("/opaque-cwtools-workspace", "stellaris") },
		]);
		mocks.existAndIsExe.mockImplementation((p: string) => Promise.resolve(!p.endsWith("imperator")));
		assert.deepStrictEqual(await detectGameAndVanilla(root), {
			languageId: "hoi4",
			source: "executable",
		});
	});

	test("a hit in a spelling the patterns lack still counts for its game", async () => {
		mocks.findFiles.mockResolvedValue([
			{ fsPath: path.join("/opaque-cwtools-workspace", "Hoi4") },
		]);
		assert.deepStrictEqual(await detectGameAndVanilla(root), {
			languageId: "hoi4",
			source: "executable",
		});
	});

	test("hits that are not executables leave the generic language", async () => {
		mocks.existAndIsExe.mockResolvedValue(false);
		assert.deepStrictEqual(await detectGameAndVanilla(root), {
			languageId: "paradox",
			source: "default",
		});
	});

	test("descriptor-bearing HOI4 content survives relocation beneath game-named ancestors", async () => {
		const temp = await fs.mkdtemp(path.join(os.tmpdir(), "cwtools-detection-"));
		mocks.findFiles.mockResolvedValue([]);
		try {
			for (const parent of ["neutral", "stellaris", "europa"]) {
				const folder = path.join(temp, parent, "Millennium-Dawn");
				await fs.mkdir(path.join(folder, "common", "ai_strategy"), { recursive: true });
				await fs.writeFile(path.join(folder, "descriptor.mod"), 'name="MD fixture"');
				mocks.findFiles.mockClear();
				assert.deepStrictEqual(await detectGameAndVanilla({
					uri: { fsPath: folder }, name: "Millennium-Dawn", index: 0,
				} as never), { languageId: "hoi4", source: "markers" });
				assert.strictEqual(mocks.findFiles.mock.calls.length, 0);
			}
		} finally {
			await fs.rm(temp, { recursive: true, force: true });
		}
	});

	test("a recognized folder-name hint skips executable searches", async () => {
		const temp = await fs.mkdtemp(path.join(os.tmpdir(), "cwtools-detection-"));
		const folder = path.join(temp, "HOI4_Mod");
		await fs.mkdir(folder);
		try {
			assert.deepStrictEqual(await detectGameAndVanilla({
				uri: { fsPath: folder }, name: "HOI4_Mod", index: 0,
			} as never), { languageId: "hoi4", source: "markers" });
			assert.strictEqual(mocks.findFiles.mock.calls.length, 0);
		} finally {
			await fs.rm(temp, { recursive: true, force: true });
		}
	});

	test("falls back to the generic language when nothing identifies the game", async () => {
		mocks.findFiles.mockResolvedValue([]);

		assert.deepStrictEqual(await detectGameAndVanilla(root), {
			languageId: "paradox",
			source: "default",
		});
	});

	test("searches for executables under the selected workspace root", async () => {
		const selectedRoot = {
			uri: { fsPath: "/selected-root" },
			name: "selected-root",
			index: 1,
		} as never;
		mocks.findFiles.mockResolvedValue([]);

		await detectGameAndVanilla(selectedRoot);

		assert.strictEqual(mocks.findFiles.mock.calls.length, 1);
		const calls = mocks.findFiles.mock.calls as unknown as Array<
			[{ root: unknown }]
		>;
		assert.ok(
			calls.every(([pattern]) => pattern.root === selectedRoot),
			"every executable search should use the selected root",
		);
	});
});
