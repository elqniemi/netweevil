/**
 * The two widths of the engine module. The default module has a 32-bit
 * memory: pointers and sizes are `i32`, which JavaScript sees as numbers.
 * The optional second module (`scripts/build_web.sh --wasm64`) has a 64-bit
 * memory: pointers and sizes are `i64`, which JavaScript sees as `bigint`,
 * and records that hold them are wider. Both fit a number exactly, because
 * no browser offers a memory anywhere near 2^53 bytes, so the host works
 * with numbers and converts at the edge.
 */

export interface Abi {
  /** Whether the module's memory is 64-bit. */
  wide: boolean;
  /** Bytes of a pointer or a size in memory. */
  pointerBytes: 4 | 8;
  /** A pointer or size as the module's functions take it. */
  toModule(value: number): number | bigint;
  /** Reads a pointer or a size from memory. */
  readSize(view: DataView, at: number): number;
  /** Writes a pointer or a size to memory. */
  writeSize(view: DataView, at: number, value: number): void;
}

export const ABI32: Abi = {
  wide: false,
  pointerBytes: 4,
  toModule: (value) => value,
  readSize: (view, at) => view.getUint32(at, true),
  writeSize: (view, at, value) => view.setUint32(at, value, true),
};

export const ABI64: Abi = {
  wide: true,
  pointerBytes: 8,
  toModule: (value) => BigInt(value),
  readSize: (view, at) => Number(view.getBigUint64(at, true)),
  writeSize: (view, at, value) => view.setBigUint64(at, BigInt(value), true),
};

/** A pointer or size the module passed or returned, as a number. */
export function fromModule(value: number | bigint): number {
  // A 32-bit pointer above 2 GiB arrives as a negative number.
  return typeof value === "bigint" ? Number(value) : value >>> 0;
}

type HostFunction = (...args: never[]) => unknown;

/**
 * Host functions as a module of this width calls them: they take numbers,
 * and pointers without a sign. Every 32-bit argument of these calls is
 * unsigned. The 64-bit module passes `bigint` where the other passes a
 * number; arguments that are 64-bit in both (file offsets, times) only ever
 * go through `Number` in the host, so there they may be narrowed too.
 */
export function hostFunctions<T extends Record<string, HostFunction>>(functions: T, abi: Abi): T {
  const adapted: Record<string, HostFunction> = {};
  const convert = abi.wide
    ? (value: number | bigint) => (typeof value === "bigint" ? Number(value) : value >>> 0)
    : (value: number | bigint) => (typeof value === "bigint" ? value : value >>> 0);
  for (const [name, work] of Object.entries(functions)) {
    const call = work as (...args: unknown[]) => unknown;
    adapted[name] = (...args: (number | bigint)[]) => call(...args.map(convert));
  }
  return adapted as T;
}

/** Throws when the browser has no memory of this width or refuses the maximum. */
export function createMemory(initialPages: number, maximumPages: number, abi: Abi): WebAssembly.Memory {
  if (!abi.wide) return new WebAssembly.Memory({ initial: initialPages, maximum: maximumPages });
  // The type of the descriptor in TypeScript's library has no 64-bit form.
  const descriptor = { address: "i64", initial: BigInt(initialPages), maximum: BigInt(maximumPages) };
  return new WebAssembly.Memory(descriptor as unknown as WebAssembly.MemoryDescriptor);
}

/** Grows a memory by `pages`; throws when the browser refuses. */
export function growMemory(memory: WebAssembly.Memory, pages: number, abi: Abi): void {
  memory.grow(abi.toModule(pages) as number);
}

export interface ReplyRecord {
  status: number;
  bodyPointer: number;
  bodyLength: number;
  metaPointer: number;
  metaLength: number;
}

/** Reads the `Reply` record of `crates/wasm/src/lib.rs`: a 32-bit status, then pointer, length and capacity of the body and of the metadata. */
export function readReply(view: DataView, pointer: number, abi: Abi): ReplyRecord {
  const field = (index: number) => abi.readSize(view, pointer + index * abi.pointerBytes);
  return {
    status: view.getUint32(pointer, true),
    bodyPointer: field(1),
    bodyLength: field(2),
    metaPointer: field(4),
    metaLength: field(5),
  };
}
