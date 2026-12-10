import { describe, expect, it } from "vitest";
import { ABI32, ABI64, fromModule, hostFunctions, readReply, type Abi } from "../src/engine/abi";
import { WASM64_LIMIT_BYTES, WASM_LIMIT_BYTES, defaultBudget, pagesFor } from "../src/engine/budget";
import { largestMemory64 } from "../src/engine/memory64";
import { MemoryBacking, Vfs } from "../src/engine/vfs";
import { createWasi } from "../src/engine/wasi";

const GIB = 1024 ** 3;

describe("module widths", () => {
  it("reads a 32-bit pointer above 2 GiB without its sign", () => {
    expect(fromModule(-2147483648)).toBe(2 * GIB);
    expect(fromModule(5n * BigInt(GIB))).toBe(5 * GIB);
  });

  it("gives the host numbers, whatever the module passes", () => {
    const seen: unknown[][] = [];
    const work = { call: (...args: never[]) => void seen.push([...args]) };
    (hostFunctions(work, ABI32).call as (...args: unknown[]) => void)(-4, 7n);
    (hostFunctions(work, ABI64).call as (...args: unknown[]) => void)(3, 5n * BigInt(GIB), -8n);
    // A 64-bit argument of the 32-bit module is a file offset or a time, not a pointer.
    expect(seen).toEqual([
      [4294967292, 7n],
      [3, 5 * GIB, -8],
    ]);
  });

  it("reads a reply record of either width", () => {
    const narrow = new DataView(new ArrayBuffer(64));
    [200, 1000, 10, 16, 2000, 20, 32].forEach((value, index) => narrow.setUint32(8 + index * 4, value, true));
    expect(readReply(narrow, 8, ABI32)).toEqual({ status: 200, bodyPointer: 1000, bodyLength: 10, metaPointer: 2000, metaLength: 20 });
    const wide = new DataView(new ArrayBuffer(64));
    wide.setUint32(8, 200, true);
    [5 * GIB, 10, 16, 6 * GIB, 20, 32].forEach((value, index) => wide.setBigUint64(16 + index * 8, BigInt(value), true));
    expect(readReply(wide, 8, ABI64)).toEqual({ status: 200, bodyPointer: 5 * GIB, bodyLength: 10, metaPointer: 6 * GIB, metaLength: 20 });
  });
});

describe.each([
  ["32-bit", ABI32],
  ["64-bit", ABI64],
] as [string, Abi][])("WASI calls of the %s module", (_, abi) => {
  const setup = () => {
    const vfs = new Vfs();
    vfs.writable = true;
    vfs.mount(".netweevil/uploads/a.txt", new MemoryBacking(new TextEncoder().encode("hello engine")), { persist: false });
    const memory = { buffer: new ArrayBuffer(4096) } as WebAssembly.Memory;
    const lines: string[] = [];
    const wasi = createWasi(vfs, { memory, onOutput: (line) => lines.push(line), abi }) as unknown as Record<string, (...args: (number | bigint)[]) => number>;
    const view = new DataView(memory.buffer);
    const bytes = new Uint8Array(memory.buffer);
    const word = (value: number) => abi.toModule(value);
    const put = (at: number, text: string) => {
      const encoded = new TextEncoder().encode(text);
      bytes.set(encoded, at);
      return encoded.length;
    };
    return { wasi, view, bytes, word, put, lines };
  };
  const text = (bytes: Uint8Array, at: number, length: number) => new TextDecoder().decode(bytes.slice(at, at + length));

  it("opens a file, reads it into two buffers and seeks", () => {
    const { wasi, view, bytes, word, put } = setup();
    const length = put(100, ".netweevil/uploads/a.txt");
    expect(wasi.path_open(3, 0, word(100), word(length), 0, 0n, 0n, 0, word(200))).toBe(0);
    const fd = view.getUint32(200, true);
    // Two records of a pointer and a length.
    [300, 5, 400, 100].forEach((value, index) => abi.writeSize(view, 240 + index * abi.pointerBytes, value));
    expect(wasi.fd_read(fd, word(240), word(2), word(208))).toBe(0);
    expect(abi.readSize(view, 208)).toBe(12);
    expect(text(bytes, 300, 5)).toBe("hello");
    expect(text(bytes, 400, 7)).toBe(" engine");
    expect(wasi.fd_seek(fd, -6n, 2, word(216))).toBe(0);
    expect(view.getBigUint64(216, true)).toBe(6n);
    expect(wasi.fd_close(fd)).toBe(0);
  });

  it("names the mounted folder and takes output", () => {
    const { wasi, view, word, put, lines } = setup();
    expect(wasi.fd_prestat_get(3, word(64))).toBe(0);
    expect(abi.readSize(view, 64 + abi.pointerBytes)).toBe("/work".length);
    const length = put(500, "a line\n");
    abi.writeSize(view, 240, 500);
    abi.writeSize(view, 240 + abi.pointerBytes, length);
    expect(wasi.fd_write(2, word(240), word(1), word(208))).toBe(0);
    expect(abi.readSize(view, 208)).toBe(length);
    expect(lines).toEqual(["a line"]);
  });
});

describe("the size of one worker", () => {
  it("stays at 4 GB without a 64-bit engine and follows the limit with one", () => {
    expect(defaultBudget(8, 12 * GIB).workerBytes).toBe(WASM_LIMIT_BYTES);
    expect(defaultBudget(8, 12 * GIB, null, WASM64_LIMIT_BYTES).workerBytes).toBe(12 * GIB);
    expect(defaultBudget(8, 48 * GIB, null, WASM64_LIMIT_BYTES).workerBytes).toBe(16 * GIB);
    // The automatic limit is what it was.
    expect(defaultBudget(8, null, null, WASM64_LIMIT_BYTES).workerBytes).toBe(4 * GIB);
  });

  it("counts pages up to the maximum of the module", () => {
    expect(pagesFor(12 * GIB)).toBe(65536);
    expect(pagesFor(12 * GIB, true)).toBe(196608);
    expect(pagesFor(64 * GIB, true)).toBe(262144);
  });

  it("finds the largest 64-bit memory a browser accepts", () => {
    expect(largestMemory64(() => null)).toBe(16 * GIB);
    const upTo = (limit: number) => (_: number, maximum: number) => {
      if (maximum * 65536 > limit) throw new RangeError("too large");
    };
    expect(largestMemory64(upTo(8 * GIB))).toBe(8 * GIB);
    expect(largestMemory64(upTo(4 * GIB))).toBe(0);
  });
});
