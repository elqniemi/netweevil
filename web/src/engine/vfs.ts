/**
 * The engine's file system. The engine reads and writes files under
 * `/work/.netweevil` exactly as the native program does; this module keeps
 * that tree in memory and backs its files with one of three stores:
 *
 * - a `Blob` (a file the user dropped, or a file already in browser
 *   storage), read synchronously in slices so a multi-gigabyte extract is
 *   never held in one buffer;
 * - a scratch file in browser storage with a synchronous handle, for files
 *   the engine creates (written straight to disk, moved into place after
 *   the call);
 * - a growable buffer, for small files when no scratch file is free.
 *
 * Every operation here is synchronous, because the engine calls it from
 * WebAssembly. Anything that needs a promise (creating directories, moving
 * scratch files into place) happens in `storage.ts` between engine calls.
 */

export interface SyncHandle {
  read(buffer: Uint8Array, options?: { at?: number }): number;
  write(buffer: Uint8Array, options?: { at?: number }): number;
  truncate(size: number): void;
  getSize(): number;
  flush(): void;
  close(): void;
}

export interface Backing {
  size(): number;
  /** Reads into `into` from `offset`; returns the bytes read (0 at the end). */
  read(offset: number, into: Uint8Array): number;
  write(offset: number, data: Uint8Array): number;
  truncate(size: number): void;
}

/** Smallest slice read from a blob; later small reads are served from it. */
const READ_AHEAD = 1 << 20;
/** Most bytes handed to the browser in one read or write. With a 64-bit engine a single call can be larger than browsers take. */
const LARGEST_STEP = 64 << 20;

/** Minimal shape of `FileReaderSync`, which only exists in workers. */
interface SyncReader {
  readAsArrayBuffer(blob: Blob): ArrayBuffer;
}

let syncReader: SyncReader | null = null;

function readBlob(blob: Blob): Uint8Array {
  if (!syncReader) {
    const ctor = (globalThis as { FileReaderSync?: new () => SyncReader }).FileReaderSync;
    if (!ctor) throw new Error("FileReaderSync is not available outside a worker");
    syncReader = new ctor();
  }
  return new Uint8Array(syncReader.readAsArrayBuffer(blob));
}

export class BlobBacking implements Backing {
  private window: Uint8Array | null = null;
  private windowStart = 0;

  constructor(
    readonly blob: Blob,
    private readonly reader: (blob: Blob) => Uint8Array = readBlob,
  ) {}

  size(): number {
    return this.blob.size;
  }

  read(offset: number, into: Uint8Array): number {
    const size = this.blob.size;
    if (offset >= size) return 0;
    const length = Math.min(into.length, size - offset);
    if (length >= READ_AHEAD) {
      for (let done = 0; done < length; done += LARGEST_STEP) {
        into.set(this.reader(this.blob.slice(offset + done, offset + Math.min(length, done + LARGEST_STEP))), done);
      }
      return length;
    }
    const window = this.window;
    if (!window || offset < this.windowStart || offset + length > this.windowStart + window.length) {
      const end = Math.min(size, offset + READ_AHEAD);
      this.window = this.reader(this.blob.slice(offset, end));
      this.windowStart = offset;
    }
    const start = offset - this.windowStart;
    into.set(this.window!.subarray(start, start + length));
    return length;
  }

  write(): number {
    throw new VfsError("ACCES");
  }

  truncate(): void {
    throw new VfsError("ACCES");
  }

  /** Drops the cached slice (called when the file is closed). */
  release(): void {
    this.window = null;
  }
}

export class MemoryBacking implements Backing {
  private bytes: Uint8Array;
  private length = 0;

  constructor(initial?: Uint8Array) {
    this.bytes = initial ?? new Uint8Array(0);
    this.length = this.bytes.length;
  }

  size(): number {
    return this.length;
  }

  read(offset: number, into: Uint8Array): number {
    if (offset >= this.length) return 0;
    const length = Math.min(into.length, this.length - offset);
    into.set(this.bytes.subarray(offset, offset + length));
    return length;
  }

  write(offset: number, data: Uint8Array): number {
    const end = offset + data.length;
    if (end > this.bytes.length) {
      const grown = new Uint8Array(Math.max(end, this.bytes.length * 2, 4096));
      grown.set(this.bytes.subarray(0, this.length));
      this.bytes = grown;
    }
    this.bytes.set(data, offset);
    if (end > this.length) this.length = end;
    return data.length;
  }

  truncate(size: number): void {
    if (size < this.length) this.bytes.fill(0, size, this.length);
    else if (size > this.bytes.length) this.write(size - 1, new Uint8Array(1));
    this.length = size;
  }

  contents(): Uint8Array {
    return this.bytes.subarray(0, this.length);
  }
}

export class HandleBacking implements Backing {
  constructor(readonly handle: SyncHandle) {}

  size(): number {
    return this.handle.getSize();
  }

  read(offset: number, into: Uint8Array): number {
    let read = 0;
    while (read < into.length) {
      const count = this.handle.read(into.subarray(read, read + LARGEST_STEP), { at: offset + read });
      if (count <= 0) break;
      read += count;
    }
    return read;
  }

  write(offset: number, data: Uint8Array): number {
    let written = 0;
    while (written < data.length) {
      const count = this.handle.write(data.subarray(written, written + LARGEST_STEP), { at: offset + written });
      if (count <= 0) throw new VfsError("IO");
      written += count;
    }
    return written;
  }

  truncate(size: number): void {
    this.handle.truncate(size);
  }
}

export type ErrorCode = "NOENT" | "EXIST" | "NOTDIR" | "ISDIR" | "NOTEMPTY" | "ACCES" | "INVAL" | "IO" | "NOSPC";

export class VfsError extends Error {
  constructor(readonly code: ErrorCode) {
    super(code);
  }
}

export interface FileNode {
  kind: "file";
  backing: Backing;
  mtimeMs: number;
  /** Whether the file belongs in browser storage (user uploads do not). */
  persist: boolean;
  /** Path the content currently has in browser storage, if any. */
  storedAt: string | null;
  /** Content differs from what `storedAt` holds. */
  dirty: boolean;
  /** Scratch file holding the content until the next flush. */
  scratch: ScratchSlot | null;
}

export interface DirNode {
  kind: "dir";
  children: Map<string, Node>;
  mtimeMs: number;
  persist: boolean;
}

export type Node = FileNode | DirNode;

/** A file in the scratch directory, opened ahead of the call that uses it. */
export interface ScratchSlot {
  name: string;
  handle: SyncHandle;
}

export interface OpenFlags {
  create?: boolean;
  exclusive?: boolean;
  truncate?: boolean;
  directory?: boolean;
}

function splitPath(path: string): string[] {
  const parts: string[] = [];
  for (const part of path.split("/")) {
    if (part === "" || part === ".") continue;
    if (part === "..") parts.pop();
    else parts.push(part);
  }
  return parts;
}

export class Vfs {
  readonly root: DirNode = { kind: "dir", children: new Map(), mtimeMs: Date.now(), persist: true };
  /** Stored paths whose files were deleted or replaced since the last flush. */
  readonly orphans = new Set<string>();
  /** Set by any change that the next flush has to carry to storage. */
  changed = false;
  /** Scratch files ready for use by files the engine creates. */
  scratch: ScratchSlot[] = [];
  /** When false, created files are kept in memory and never stored. */
  writable = true;

  private walk(parts: string[]): Node | null {
    let node: Node = this.root;
    for (const part of parts) {
      if (node.kind !== "dir") return null;
      const next = node.children.get(part);
      if (!next) return null;
      node = next;
    }
    return node;
  }

  lookup(path: string): Node | null {
    return this.walk(splitPath(path));
  }

  private parentOf(path: string): { dir: DirNode; name: string } {
    const parts = splitPath(path);
    const name = parts.pop();
    if (name === undefined) throw new VfsError("INVAL");
    const dir = this.walk(parts);
    if (!dir) throw new VfsError("NOENT");
    if (dir.kind !== "dir") throw new VfsError("NOTDIR");
    return { dir, name };
  }

  mkdir(path: string): void {
    const { dir, name } = this.parentOf(path);
    if (dir.children.has(name)) throw new VfsError("EXIST");
    dir.children.set(name, { kind: "dir", children: new Map(), mtimeMs: Date.now(), persist: dir.persist });
    this.changed = true;
  }

  /** Creates the directories of `path` that do not exist yet. */
  mkdirAll(path: string, persist = true): DirNode {
    let node: DirNode = this.root;
    for (const part of splitPath(path)) {
      let next = node.children.get(part);
      if (!next) {
        next = { kind: "dir", children: new Map(), mtimeMs: Date.now(), persist };
        node.children.set(part, next);
      }
      if (next.kind !== "dir") throw new VfsError("NOTDIR");
      node = next;
    }
    return node;
  }

  /** Places a file the page supplies (an upload, or a file found in storage). */
  mount(path: string, backing: Backing, options: { persist: boolean; storedAt?: string | null; mtimeMs?: number }): FileNode {
    const parts = splitPath(path);
    const name = parts.pop()!;
    const dir = this.mkdirAll(parts.join("/"));
    const previous = dir.children.get(name);
    if (previous?.kind === "file") this.discard(previous);
    const node: FileNode = {
      kind: "file",
      backing,
      mtimeMs: options.mtimeMs ?? Date.now(),
      persist: options.persist,
      storedAt: options.storedAt ?? null,
      dirty: false,
      scratch: null,
    };
    dir.children.set(name, node);
    return node;
  }

  open(path: string, flags: OpenFlags): Node {
    const existing = this.lookup(path);
    if (existing) {
      if (flags.create && flags.exclusive) throw new VfsError("EXIST");
      if (flags.directory && existing.kind !== "dir") throw new VfsError("NOTDIR");
      if (existing.kind === "file" && flags.truncate) this.replaceContent(existing);
      return existing;
    }
    if (!flags.create) throw new VfsError("NOENT");
    const { dir, name } = this.parentOf(path);
    const node: FileNode = {
      kind: "file",
      backing: new MemoryBacking(),
      mtimeMs: Date.now(),
      persist: dir.persist,
      storedAt: null,
      dirty: true,
      scratch: null,
    };
    this.assignStore(node);
    dir.children.set(name, node);
    this.changed = true;
    return node;
  }

  /** Gives a new or truncated file somewhere to write. */
  private assignStore(node: FileNode): void {
    const slot = node.persist && this.writable ? this.scratch.pop() : undefined;
    if (slot) {
      slot.handle.truncate(0);
      node.scratch = slot;
      node.backing = new HandleBacking(slot.handle);
    } else {
      node.scratch = null;
      node.backing = new MemoryBacking();
    }
  }

  private replaceContent(node: FileNode): void {
    if (node.scratch) {
      node.scratch.handle.truncate(0);
    } else if (node.backing instanceof MemoryBacking) {
      node.backing.truncate(0);
    } else {
      // A stored file being rewritten: the new content goes to a new store
      // and takes the old one's place at the next flush.
      this.assignStore(node);
    }
    node.dirty = true;
    node.mtimeMs = Date.now();
    this.changed = true;
  }

  /** Makes `node` writable in place, copying stored content when it must. */
  prepareWrite(node: FileNode): void {
    if (node.backing instanceof BlobBacking) {
      if (!node.persist) throw new VfsError("ACCES");
      const old = node.backing;
      this.assignStore(node);
      const fresh: Backing = node.backing;
      const buffer = new Uint8Array(Math.min(old.size(), 4 << 20) || 1);
      let offset = 0;
      for (;;) {
        const count = old.read(offset, buffer);
        if (count === 0) break;
        fresh.write(offset, buffer.subarray(0, count));
        offset += count;
      }
    }
    node.dirty = true;
    node.mtimeMs = Date.now();
    this.changed = true;
  }

  private discard(node: FileNode): void {
    if (node.storedAt) this.orphans.add(node.storedAt);
    if (node.scratch) {
      node.scratch.handle.truncate(0);
      this.scratch.push(node.scratch);
      node.scratch = null;
    }
    this.changed = true;
  }

  unlink(path: string): void {
    const { dir, name } = this.parentOf(path);
    const node = dir.children.get(name);
    if (!node) throw new VfsError("NOENT");
    if (node.kind === "dir") throw new VfsError("ISDIR");
    this.discard(node);
    dir.children.delete(name);
  }

  rmdir(path: string): void {
    const { dir, name } = this.parentOf(path);
    const node = dir.children.get(name);
    if (!node) throw new VfsError("NOENT");
    if (node.kind !== "dir") throw new VfsError("NOTDIR");
    if (node.children.size > 0) throw new VfsError("NOTEMPTY");
    dir.children.delete(name);
    this.orphans.add(splitPath(path).join("/"));
    this.changed = true;
  }

  rename(from: string, to: string): void {
    const source = this.parentOf(from);
    const node = source.dir.children.get(source.name);
    if (!node) throw new VfsError("NOENT");
    const target = this.parentOf(to);
    const replaced = target.dir.children.get(target.name);
    if (replaced) {
      if (replaced.kind === "dir") throw new VfsError(node.kind === "dir" ? "NOTEMPTY" : "ISDIR");
      if (node.kind === "dir") throw new VfsError("NOTDIR");
      this.discard(replaced);
    }
    source.dir.children.delete(source.name);
    target.dir.children.set(target.name, node);
    this.changed = true;
  }

  list(path: string): [string, Node][] {
    const node = this.lookup(path);
    if (!node) throw new VfsError("NOENT");
    if (node.kind !== "dir") throw new VfsError("NOTDIR");
    return [...node.children.entries()];
  }

  /** Every file with its path, depth first. */
  *files(dir: DirNode = this.root, prefix = ""): Generator<[string, FileNode]> {
    for (const [name, node] of dir.children) {
      const path = prefix ? `${prefix}/${name}` : name;
      if (node.kind === "dir") yield* this.files(node, path);
      else yield [path, node];
    }
  }

  /** Every directory path, parents before children. */
  *dirs(dir: DirNode = this.root, prefix = ""): Generator<[string, DirNode]> {
    for (const [name, node] of dir.children) {
      if (node.kind !== "dir") continue;
      const path = prefix ? `${prefix}/${name}` : name;
      yield [path, node];
      yield* this.dirs(node, path);
    }
  }
}
