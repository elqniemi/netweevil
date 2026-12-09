/**
 * Carries the engine's file tree to and from the browser's private storage
 * (the origin private file system). Runs in the engine worker, between
 * engine calls: these functions wait on promises, which the engine cannot.
 */

import { BlobBacking, MemoryBacking, Vfs, type FileNode, type SyncHandle } from "./vfs";

/** Storage directory that holds the engine's `.netweevil` state. */
export const STATE_DIR = "netweevil-state";
/** Storage directory of files being written; emptied at start. */
const SCRATCH_DIR = "netweevil-scratch";
/** Where the state directory appears to the engine, under its root. */
export const STATE_PATH = ".netweevil";

type FileHandle = FileSystemFileHandle & {
  createSyncAccessHandle(): Promise<SyncHandle>;
  move?(directory: FileSystemDirectoryHandle, name: string): Promise<void>;
};

type DirectoryHandle = FileSystemDirectoryHandle & {
  entries(): AsyncIterableIterator<[string, FileSystemHandle]>;
};

export class Storage {
  private scratchFiles = new Map<string, FileHandle>();
  private scratchSequence = 0;

  private constructor(
    private readonly state: DirectoryHandle,
    private readonly scratch: DirectoryHandle,
    private readonly workerId: string,
  ) {}

  static async open(workerId: string): Promise<Storage> {
    const root = await navigator.storage.getDirectory();
    const state = (await root.getDirectoryHandle(STATE_DIR, { create: true })) as DirectoryHandle;
    const scratch = (await root.getDirectoryHandle(SCRATCH_DIR, { create: true })) as DirectoryHandle;
    return new Storage(state, scratch, workerId);
  }

  /** Removes what an interrupted session left behind. Only the writer does this. */
  async cleanUp(): Promise<void> {
    for await (const [name] of this.scratch.entries()) {
      await this.scratch.removeEntry(name).catch(() => undefined);
    }
    const sweep = async (dir: DirectoryHandle) => {
      for await (const [name, handle] of dir.entries()) {
        if (handle.kind === "directory") await sweep(handle as DirectoryHandle);
        else if (name.includes(".partial-") || name.endsWith(".uploading")) await dir.removeEntry(name).catch(() => undefined);
      }
    };
    await sweep(this.state);
  }

  /** Rebuilds the stored part of the tree; mounted uploads are kept. */
  async load(vfs: Vfs): Promise<void> {
    const kept: [string, FileNode][] = [];
    for (const [path, node] of vfs.files()) {
      if (!node.persist) kept.push([path, node]);
    }
    vfs.root.children.clear();
    vfs.orphans.clear();
    const walk = async (dir: DirectoryHandle, path: string) => {
      vfs.mkdirAll(path);
      for await (const [name, handle] of dir.entries()) {
        const child = `${path}/${name}`;
        if (handle.kind === "directory") {
          await walk(handle as DirectoryHandle, child);
        } else {
          const file = await (handle as FileSystemFileHandle).getFile();
          vfs.mount(child, new BlobBacking(file), { persist: true, storedAt: child, mtimeMs: file.lastModified });
        }
      }
    };
    await walk(this.state, STATE_PATH);
    for (const [path, node] of kept) {
      vfs.mount(path, node.backing, { persist: false, mtimeMs: node.mtimeMs });
    }
    vfs.changed = false;
  }

  /** Opens scratch files until `count` are ready for the next call. */
  async prepareScratch(vfs: Vfs, count: number): Promise<void> {
    while (vfs.scratch.length < count) {
      const name = `${this.workerId}-${this.scratchSequence++}`;
      const file = (await this.scratch.getFileHandle(name, { create: true })) as FileHandle;
      const handle = await file.createSyncAccessHandle();
      this.scratchFiles.set(name, file);
      vfs.scratch.push({ name, handle });
    }
  }

  private async directory(path: string, create: boolean): Promise<DirectoryHandle> {
    let dir = this.state;
    for (const part of path.split("/").filter(Boolean)) {
      dir = (await dir.getDirectoryHandle(part, { create })) as DirectoryHandle;
    }
    return dir;
  }

  /** `path` relative to the state directory, or null when it lies outside it. */
  private relative(path: string): string | null {
    if (path === STATE_PATH) return "";
    return path.startsWith(`${STATE_PATH}/`) ? path.slice(STATE_PATH.length + 1) : null;
  }

  private async remove(path: string): Promise<void> {
    const relative = this.relative(path);
    if (!relative) return;
    const parts = relative.split("/");
    const name = parts.pop()!;
    try {
      const dir = await this.directory(parts.join("/"), false);
      await dir.removeEntry(name, { recursive: true });
    } catch {
      // Already gone.
    }
  }

  private async place(file: FileHandle, dir: DirectoryHandle, name: string): Promise<void> {
    await dir.removeEntry(name).catch(() => undefined);
    if (file.move) {
      await file.move(dir, name);
      return;
    }
    // Browsers without `move`: copy through a stream, then drop the source.
    const target = await dir.getFileHandle(name, { create: true });
    const writable = await target.createWritable();
    await (await file.getFile()).stream().pipeTo(writable);
  }

  /** Writes every change the engine made since the last flush to storage. */
  async flush(vfs: Vfs): Promise<void> {
    if (!vfs.changed) return;
    const live = new Set<string>();
    for (const [path] of vfs.files()) live.add(path);
    for (const orphan of vfs.orphans) {
      if (!live.has(orphan)) await this.remove(orphan);
    }
    vfs.orphans.clear();

    for (const [path, dir] of vfs.dirs()) {
      const relative = this.relative(path);
      if (relative && dir.persist) await this.directory(relative, true);
    }

    for (const [path, node] of vfs.files()) {
      const relative = this.relative(path);
      if (relative === null || !node.persist) continue;
      const parts = relative.split("/");
      const name = parts.pop()!;
      if (node.scratch) {
        const dir = await this.directory(parts.join("/"), true);
        const slot = node.scratch;
        slot.handle.flush();
        slot.handle.close();
        const file = this.scratchFiles.get(slot.name)!;
        this.scratchFiles.delete(slot.name);
        if (node.storedAt && node.storedAt !== path) await this.remove(node.storedAt);
        await this.place(file, dir, name);
        if (!file.move) await this.scratch.removeEntry(slot.name).catch(() => undefined);
        node.scratch = null;
        await this.adopt(node, dir, name, path);
      } else if (node.dirty && node.backing instanceof MemoryBacking) {
        const dir = await this.directory(parts.join("/"), true);
        if (node.storedAt && node.storedAt !== path) await this.remove(node.storedAt);
        const file = (await dir.getFileHandle(name, { create: true })) as FileHandle;
        const handle = await file.createSyncAccessHandle();
        try {
          handle.truncate(0);
          handle.write(node.backing.contents(), { at: 0 });
          handle.flush();
        } finally {
          handle.close();
        }
        node.storedAt = path;
        node.dirty = false;
      } else if (node.storedAt && node.storedAt !== path) {
        const from = this.relative(node.storedAt);
        if (from === null) continue;
        const fromParts = from.split("/");
        const fromName = fromParts.pop()!;
        const fromDir = await this.directory(fromParts.join("/"), false);
        const file = (await fromDir.getFileHandle(fromName)) as FileHandle;
        const dir = await this.directory(parts.join("/"), true);
        await this.place(file, dir, name);
        if (!file.move) await fromDir.removeEntry(fromName).catch(() => undefined);
        await this.adopt(node, dir, name, path);
      }
    }
    vfs.changed = false;
  }

  private async adopt(node: FileNode, dir: DirectoryHandle, name: string, path: string): Promise<void> {
    const stored = await (await dir.getFileHandle(name)).getFile();
    node.backing = new BlobBacking(stored);
    node.storedAt = path;
    node.dirty = false;
  }
}
