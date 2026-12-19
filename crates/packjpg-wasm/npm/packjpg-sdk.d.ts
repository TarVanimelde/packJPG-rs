export type BinaryInput = Uint8Array | ArrayBuffer | ArrayBufferView;

export type PackJPGFormat = 'jpg' | 'pjg' | 'unknown';

export interface ConvertOptions {
	/** Strip optional APP/COM metadata and rebuild a minimal JPEG header on encode (`-d`). Default: `false`. */
	discardMeta?: boolean;
	/** Error tolerance (`1` = fail on warnings or errors, `2` = tolerate non-fatal warnings). Default: `1`. */
	errTol?: 1 | 2;
}

export interface PackJPGModuleOptions {
	locateFile?: (path: string, scriptDirectory: string) => string | URL;
	wasmBinary?: Uint8Array | ArrayBuffer | ArrayBufferView;
	[key: string]: unknown;
}

export interface PackJPGInstance {
	/** Returns the library version string (e.g. `"packJPG v2.5n"`). */
	version(): string;
	/** Inspects the 2-byte header magic (allocates only the short returned format string in Wasm memory). */
	probeFormat(input: BinaryInput): PackJPGFormat;
	/** Auto-detects `.jpg` vs `.pjg` from magic bytes and converts in memory. */
	convert(input: BinaryInput, options?: ConvertOptions): Uint8Array;
	/** Compresses a JPEG buffer (`0xFF 0xD8`) into a `.pjg` `Uint8Array`. */
	compress(jpegInput: BinaryInput, options?: ConvertOptions): Uint8Array;
	/** Decompresses a `.pjg` buffer (`'JS'`) back into the bit-identical `.jpg` `Uint8Array`. */
	decompress(pjgInput: BinaryInput, options?: ConvertOptions): Uint8Array;
	/** Underlying wasm-bindgen exports object. */
	readonly _module: unknown;
}

export declare function initPackJPG(moduleOptions?: PackJPGModuleOptions): Promise<PackJPGInstance>;
export default initPackJPG;
