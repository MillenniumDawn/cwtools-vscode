import * as assert from "assert";
import { suite, test, vi } from "vitest";
import type { ExtensionContext, TextDocumentContentProvider, Uri } from "vscode";
import type * as VscodeStub from "./_stubs/vscode";

const state = vi.hoisted(() => ({
	executeCommand: vi.fn(),
	providers: new Map<string, unknown>(),
}));

vi.mock("vscode", async (importOriginal) => {
	const original = await importOriginal<typeof VscodeStub>();
	return {
		...original,
		commands: { executeCommand: state.executeCommand },
		workspace: {
			...original.workspace,
			registerTextDocumentContentProvider: (scheme: string, provider: unknown) => {
				state.providers.set(scheme, provider);
				return { dispose: () => state.providers.delete(scheme) };
			},
		},
	};
});

import { PACKED_SCHEME, registerPackedFiles } from "../../src/host/packedFiles";

suite("files in DLC archives", () => {
	test("the server supplies the text for the address it gave out", async () => {
		const address = `${PACKED_SCHEME}:/game/dlc/dlc001/dlc001.zip/common/a.txt`;
		state.executeCommand.mockResolvedValue("a = b\n");
		const subscriptions: Array<{ dispose(): void }> = [];
		registerPackedFiles({ subscriptions } as unknown as ExtensionContext);

		const provider = state.providers.get(PACKED_SCHEME) as TextDocumentContentProvider;
		const uri = { toString: () => address } as Uri;
		const text = await provider.provideTextDocumentContent(uri, {} as never);

		assert.strictEqual(text, "a = b\n");
		assert.deepStrictEqual(state.executeCommand.mock.calls, [["getPackedText", address]]);
		for (const subscription of subscriptions) subscription.dispose();
		assert.strictEqual(state.providers.size, 0);
	});
});
