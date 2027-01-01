// Single source of truth for supported games. Everything here is pure data —
// no vscode import — so vitest owns it (see vitest.config.mts).
export interface GameDef {
	id: string;
	display: string;
	repo: string;
	// Rules commit the extension fetches. Bumped by scripts/build/rules_pins.py.
	repoRef: string;
	// Branch whose newest commit replaces repoRef. A version that is out follows it
	// for good, so rules it cannot read have to go to another branch.
	repoBranch?: string;
	exeName: string;
	// Matched against lowercased folder names.
	folderHint: RegExp;
	// Vanilla Steam install folder names, lowercased.
	vanillaFolders: string[];
	// A content marker for opaque folder names.
	contentHint: string;
	// More of them, for a smaller mod without that one. Only this game has these folders.
	moreContentHints: string[];
}

export const RULES_MANIFEST_REVISION = 13;

// The first game wins where a folder holds the content markers of several.
export const GAMES: GameDef[] = [
	{
		id: "stellaris",
		display: "Stellaris",
		repo: "https://github.com/MillenniumDawn/cwtools-stellaris-config",
		repoRef: "355458b9ca29f2eeacbee1b0dd5684d66178658a", // 2026-12-22
		exeName: "stellaris",
		folderHint: /stellaris/,
		vanillaFolders: ["stellaris"],
		contentHint: "common/species_classes",
		moreContentHints: [
			"common/ascension_perks",
			"common/governments/civics",
			"common/pop_jobs",
			"common/ship_sizes",
		],
	},
	{
		id: "hoi4",
		display: "Hearts of Iron IV",
		// Overridable so the rules-sync host suite can point hoi4 at a local,
		// checked-in bare repo instead of the real network (see
		// extension/test/host/rulesSync.test.ts). Unset in every real install.
		repo:
			process.env.CWTOOLS_TEST_HOI4_REPO ||
			"https://github.com/MillenniumDawn/cwtools-hoi4-config",
		repoBranch: process.env.CWTOOLS_TEST_HOI4_REF ? undefined : "master",
		repoRef:
			process.env.CWTOOLS_TEST_HOI4_REF ||
			"92aa2d018e8625ba098ce5b8657da162b91c6575", // 2026-12-28
		exeName: "hoi4",
		folderHint: /(hoi4|hearts)/,
		vanillaFolders: ["hearts of iron iv"],
		contentHint: "common/ai_strategy",
		moreContentHints: [
			"common/national_focus",
			"common/decisions/categories",
			"common/characters",
			"common/units/equipment",
			"history/states",
		],
	},
	{
		id: "eu4",
		display: "Europa Universalis IV",
		repo: "https://github.com/MillenniumDawn/cwtools-eu4-config",
		repoRef: "169ae14555dfaa510f60ca259bfbe5dedf37a853", // 2026-12-22
		exeName: "eu4",
		// Not EU5, which has no rules here.
		folderHint: /eu4|europa(?! universalis v\b)/,
		vanillaFolders: ["europa universalis iv"],
		contentHint: "common/great_projects",
		moreContentHints: [
			"common/estate_privileges",
			"common/government_reforms",
			"common/province_triggered_modifiers",
			"common/trade_companies",
		],
	},
];

export interface RulesRepo {
	repo: string;
	ref: string;
	branch?: string;
}

export const LANGUAGE_REPOS: Record<string, RulesRepo> = Object.fromEntries(
	GAMES.map((g) => [
		g.id,
		{ repo: g.repo, ref: g.repoRef, branch: g.repoBranch },
	]),
);
