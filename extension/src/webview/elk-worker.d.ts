declare module "elkjs/lib/elk-worker.min.js" {
	// esbuild inlines this file as text (--loader:.min.js=text).
	const source: string;
	export default source;
}
