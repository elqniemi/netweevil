import { describe, expect, it } from "vitest";
import { BlobBacking, MemoryBacking, Vfs, VfsError } from "../src/engine/vfs";

const bytes = (text: string) => new TextEncoder().encode(text);
const text = (data: Uint8Array) => new TextDecoder().decode(data);

function codeOf(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return error instanceof VfsError ? error.code : String(error);
  }
  return "ok";
}

describe("Vfs", () => {
  it("creates, writes, reads and lists files", () => {
    const vfs = new Vfs();
    vfs.mkdirAll("a/b");
    const node = vfs.open("a/b/file.txt", { create: true });
    expect(node.kind).toBe("file");
    if (node.kind !== "file") return;
    node.backing.write(0, bytes("hello"));
    const out = new Uint8Array(5);
    expect(node.backing.read(0, out)).toBe(5);
    expect(text(out)).toBe("hello");
    expect(vfs.list("a/b").map(([name]) => name)).toEqual(["file.txt"]);
    expect(vfs.changed).toBe(true);
  });

  it("reports the errors the engine expects", () => {
    const vfs = new Vfs();
    vfs.mkdirAll("dir");
    vfs.open("dir/x", { create: true });
    expect(codeOf(() => vfs.open("missing", {}))).toBe("NOENT");
    expect(codeOf(() => vfs.open("dir/x", { create: true, exclusive: true }))).toBe("EXIST");
    expect(codeOf(() => vfs.open("dir/x", { directory: true }))).toBe("NOTDIR");
    expect(codeOf(() => vfs.rmdir("dir"))).toBe("NOTEMPTY");
    vfs.unlink("dir/x");
    expect(codeOf(() => vfs.rmdir("dir"))).toBe("ok");
    expect(vfs.lookup("dir")).toBeNull();
  });

  it("renames over an existing file and normalises paths", () => {
    const vfs = new Vfs();
    vfs.mkdirAll("d");
    const a = vfs.open("d/a.tmp", { create: true });
    vfs.open("d/a", { create: true });
    if (a.kind === "file") a.backing.write(0, bytes("new"));
    vfs.rename("d/a.tmp", "./d/../d/a");
    expect(vfs.lookup("d/a.tmp")).toBeNull();
    const renamed = vfs.lookup("d/a");
    expect(renamed?.kind).toBe("file");
    if (renamed?.kind === "file") expect(renamed.backing.size()).toBe(3);
  });

  it("serves a mounted upload read-only without loading it whole", () => {
    const content = new Uint8Array(3 * 1024 * 1024).map((_, index) => index % 251);
    const reads: number[] = [];
    const reader = (blob: Blob) => {
      reads.push(blob.size);
      // The test's stand-in for FileReaderSync: slices of a known array.
      const start = Number((blob as Blob & { start?: number }).start ?? 0);
      return content.subarray(start, start + blob.size);
    };
    const blob = {
      size: content.length,
      slice(start: number, end: number) {
        return { size: end - start, start } as unknown as Blob;
      },
    } as unknown as Blob;
    const vfs = new Vfs();
    vfs.mkdirAll(".netweevil/uploads", false);
    const node = vfs.mount(".netweevil/uploads/area.osm.pbf", new BlobBacking(blob, reader), { persist: false });
    const out = new Uint8Array(16);
    expect(node.backing.read(2_000_000, out)).toBe(16);
    expect([...out]).toEqual([...content.subarray(2_000_000, 2_000_016)]);
    // One read-ahead window, not the file.
    expect(reads.length).toBe(1);
    expect(reads[0]).toBeLessThan(content.length);
    expect(codeOf(() => vfs.prepareWrite(node))).toBe("ACCES");
  });

  it("grows a memory file on writes past its end", () => {
    const backing = new MemoryBacking();
    backing.write(10, bytes("xy"));
    expect(backing.size()).toBe(12);
    backing.truncate(4);
    expect(backing.size()).toBe(4);
  });
});
