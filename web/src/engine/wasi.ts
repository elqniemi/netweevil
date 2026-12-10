/**
 * The WASI (preview 1) calls the engine module imports, over a `Vfs`.
 * Only what the module uses is here: files and directories under one
 * preopened directory, clocks, random bytes and a sleep.
 *
 * WASI is defined for 32-bit memories. The 64-bit engine module uses the
 * same calls with 64-bit pointers and sizes (`scripts/wasm64`), so every
 * pointer or size that lies in memory is read and written through the `Abi`.
 */

import { ABI32, hostFunctions, type Abi } from "./abi";
import { BlobBacking, Vfs, VfsError, type ErrorCode, type FileNode, type Node } from "./vfs";

const ERRNO = {
  SUCCESS: 0,
  ACCES: 2,
  BADF: 8,
  EXIST: 20,
  INVAL: 28,
  IO: 29,
  ISDIR: 31,
  NOENT: 44,
  NOSPC: 51,
  NOSYS: 52,
  NOTDIR: 54,
  NOTEMPTY: 55,
} as const;

const VFS_ERRNO: Record<ErrorCode, number> = {
  NOENT: ERRNO.NOENT,
  EXIST: ERRNO.EXIST,
  NOTDIR: ERRNO.NOTDIR,
  ISDIR: ERRNO.ISDIR,
  NOTEMPTY: ERRNO.NOTEMPTY,
  ACCES: ERRNO.ACCES,
  INVAL: ERRNO.INVAL,
  IO: ERRNO.IO,
  NOSPC: ERRNO.NOSPC,
};

const FILETYPE_CHARACTER_DEVICE = 2;
const FILETYPE_DIRECTORY = 3;
const FILETYPE_REGULAR_FILE = 4;

const OFLAGS_CREAT = 1;
const OFLAGS_DIRECTORY = 2;
const OFLAGS_EXCL = 4;
const OFLAGS_TRUNC = 8;
const FDFLAGS_APPEND = 1;

/** Where the engine's workspace root is mounted. */
export const PREOPEN_PATH = "/work";
const PREOPEN_FD = 3;

/** The module called `proc_exit`; the instance is finished. */
export class WasiExit extends Error {
  constructor(readonly code: number) {
    super(`engine exited with code ${code}`);
  }
}

interface OpenFile {
  node: Node;
  path: string;
  position: number;
  append: boolean;
}

export interface WasiHost {
  memory: WebAssembly.Memory;
  /** One line the engine wrote to stdout or stderr. */
  onOutput(line: string): void;
  /** Pointer width of the module; 32-bit when absent. */
  abi?: Abi;
}

export function createWasi(vfs: Vfs, host: WasiHost): Record<string, (...args: never[]) => number> {
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  const abi = host.abi ?? ABI32;
  const files = new Map<number, OpenFile>();
  let nextFd = PREOPEN_FD + 1;
  let outputBuffer = "";

  const bytes = () => new Uint8Array(host.memory.buffer);
  const view = () => new DataView(host.memory.buffer);
  const readString = (pointer: number, length: number) => decoder.decode(bytes().subarray(pointer, pointer + length));

  const guard = (work: () => number): number => {
    try {
      return work();
    } catch (error) {
      if (error instanceof VfsError) return VFS_ERRNO[error.code];
      // Browser storage refuses a write when the disk quota is used up.
      if (error instanceof DOMException && error.name === "QuotaExceededError") return ERRNO.NOSPC;
      if (error instanceof DOMException) return ERRNO.IO;
      throw error;
    }
  };

  const resolve = (fd: number, pointer: number, length: number): string | null => {
    const relative = readString(pointer, length);
    if (fd === PREOPEN_FD) return relative;
    const base = files.get(fd);
    if (!base || base.node.kind !== "dir") return null;
    return `${base.path}/${relative}`;
  };

  const writeFilestat = (pointer: number, node: Node) => {
    const data = view();
    const filetype = node.kind === "dir" ? FILETYPE_DIRECTORY : FILETYPE_REGULAR_FILE;
    const size = node.kind === "file" ? node.backing.size() : 0;
    const time = BigInt(Math.round(node.mtimeMs)) * 1_000_000n;
    data.setBigUint64(pointer, 0n, true);
    data.setBigUint64(pointer + 8, 0n, true);
    data.setUint8(pointer + 16, filetype);
    data.setBigUint64(pointer + 24, 1n, true);
    data.setBigUint64(pointer + 32, BigInt(size), true);
    data.setBigUint64(pointer + 40, time, true);
    data.setBigUint64(pointer + 48, time, true);
    data.setBigUint64(pointer + 56, time, true);
  };

  const emitOutput = (text: string) => {
    outputBuffer += text;
    for (;;) {
      const newline = outputBuffer.indexOf("\n");
      if (newline < 0) break;
      host.onOutput(outputBuffer.slice(0, newline));
      outputBuffer = outputBuffer.slice(newline + 1);
    }
  };

  const api = {
    args_get: () => ERRNO.SUCCESS,
    args_sizes_get: (countPointer: number, sizePointer: number) => {
      abi.writeSize(view(), countPointer, 0);
      abi.writeSize(view(), sizePointer, 0);
      return ERRNO.SUCCESS;
    },
    environ_get: () => ERRNO.SUCCESS,
    environ_sizes_get: (countPointer: number, sizePointer: number) => {
      abi.writeSize(view(), countPointer, 0);
      abi.writeSize(view(), sizePointer, 0);
      return ERRNO.SUCCESS;
    },
    clock_res_get: (_id: number, pointer: number) => {
      view().setBigUint64(pointer, 1000n, true);
      return ERRNO.SUCCESS;
    },
    clock_time_get: (id: number, _precision: bigint, pointer: number) => {
      const nanos = id === 0 ? BigInt(Date.now()) * 1_000_000n : BigInt(Math.round(performance.now() * 1000)) * 1000n;
      view().setBigUint64(pointer, nanos, true);
      return ERRNO.SUCCESS;
    },
    random_get: (pointer: number, length: number) => {
      const target = bytes();
      for (let offset = 0; offset < length; offset += 65536) {
        const chunk = new Uint8Array(Math.min(65536, length - offset));
        crypto.getRandomValues(chunk);
        target.set(chunk, pointer + offset);
      }
      return ERRNO.SUCCESS;
    },
    sched_yield: () => ERRNO.SUCCESS,
    proc_exit: (code: number): number => {
      throw new WasiExit(code);
    },
    /** Only used as a sleep. A worker without shared memory cannot block, so it spins. */
    poll_oneoff: (input: number, output: number, count: number, eventsPointer: number) => {
      const data = view();
      let deadline = Infinity;
      let userdata = 0n;
      for (let index = 0; index < count; index++) {
        const base = input + index * 48;
        if (data.getUint8(base + 8) !== 0) continue;
        const timeoutMs = Number(data.getBigUint64(base + 24, true)) / 1e6;
        const absolute = (data.getUint16(base + 40, true) & 1) !== 0;
        const at = absolute ? timeoutMs - (data.getUint32(base + 16, true) === 0 ? Date.now() : performance.now()) : timeoutMs;
        if (at < deadline) {
          deadline = at;
          userdata = data.getBigUint64(base, true);
        }
      }
      if (deadline === Infinity) return ERRNO.NOSYS;
      const end = performance.now() + Math.min(deadline, 1000);
      while (performance.now() < end) {
        /* spin */
      }
      const out = view();
      out.setBigUint64(output, userdata, true);
      out.setUint16(output + 8, 0, true);
      out.setUint8(output + 10, 0);
      abi.writeSize(out, eventsPointer, 1);
      return ERRNO.SUCCESS;
    },

    fd_prestat_get: (fd: number, pointer: number) => {
      if (fd !== PREOPEN_FD) return ERRNO.BADF;
      view().setUint8(pointer, 0);
      abi.writeSize(view(), pointer + abi.pointerBytes, encoder.encode(PREOPEN_PATH).length);
      return ERRNO.SUCCESS;
    },
    fd_prestat_dir_name: (fd: number, pointer: number, length: number) => {
      if (fd !== PREOPEN_FD) return ERRNO.BADF;
      bytes().set(encoder.encode(PREOPEN_PATH).subarray(0, length), pointer);
      return ERRNO.SUCCESS;
    },
    fd_fdstat_get: (fd: number, pointer: number) => {
      let filetype: number;
      if (fd <= 2) filetype = FILETYPE_CHARACTER_DEVICE;
      else if (fd === PREOPEN_FD) filetype = FILETYPE_DIRECTORY;
      else {
        const file = files.get(fd);
        if (!file) return ERRNO.BADF;
        filetype = file.node.kind === "dir" ? FILETYPE_DIRECTORY : FILETYPE_REGULAR_FILE;
      }
      const data = view();
      data.setUint8(pointer, filetype);
      data.setUint16(pointer + 2, 0, true);
      data.setBigUint64(pointer + 8, 0xffff_ffff_ffff_ffffn, true);
      data.setBigUint64(pointer + 16, 0xffff_ffff_ffff_ffffn, true);
      return ERRNO.SUCCESS;
    },
    fd_fdstat_set_flags: () => ERRNO.SUCCESS,
    fd_filestat_get: (fd: number, pointer: number) => {
      if (fd === PREOPEN_FD) {
        writeFilestat(pointer, vfs.root);
        return ERRNO.SUCCESS;
      }
      const file = files.get(fd);
      if (!file) return ERRNO.BADF;
      writeFilestat(pointer, file.node);
      return ERRNO.SUCCESS;
    },
    fd_filestat_set_size: (fd: number, size: bigint) =>
      guard(() => {
        const file = files.get(fd);
        if (!file || file.node.kind !== "file") return ERRNO.BADF;
        vfs.prepareWrite(file.node);
        file.node.backing.truncate(Number(size));
        return ERRNO.SUCCESS;
      }),
    fd_close: (fd: number) => {
      const file = files.get(fd);
      if (!file) return fd <= PREOPEN_FD ? ERRNO.SUCCESS : ERRNO.BADF;
      if (file.node.kind === "file" && file.node.backing instanceof BlobBacking) file.node.backing.release();
      files.delete(fd);
      return ERRNO.SUCCESS;
    },
    fd_sync: () => ERRNO.SUCCESS,
    fd_datasync: () => ERRNO.SUCCESS,
    fd_advise: () => ERRNO.SUCCESS,
    fd_tell: (fd: number, pointer: number) => {
      const file = files.get(fd);
      if (!file) return ERRNO.BADF;
      view().setBigUint64(pointer, BigInt(file.position), true);
      return ERRNO.SUCCESS;
    },
    fd_seek: (fd: number, offset: bigint, whence: number, pointer: number) => {
      const file = files.get(fd);
      if (!file || file.node.kind !== "file") return ERRNO.BADF;
      const base = whence === 0 ? 0 : whence === 1 ? file.position : file.node.backing.size();
      const position = base + Number(offset);
      if (position < 0) return ERRNO.INVAL;
      file.position = position;
      view().setBigUint64(pointer, BigInt(position), true);
      return ERRNO.SUCCESS;
    },
    fd_read: (fd: number, iovs: number, iovsLength: number, readPointer: number) =>
      guard(() => {
        const file = files.get(fd);
        if (!file) return fd === 0 ? (abi.writeSize(view(), readPointer, 0), ERRNO.SUCCESS) : ERRNO.BADF;
        if (file.node.kind !== "file") return ERRNO.ISDIR;
        let total = 0;
        for (let index = 0; index < iovsLength; index++) {
          const pointer = abi.readSize(view(), iovs + index * 2 * abi.pointerBytes);
          const length = abi.readSize(view(), iovs + (index * 2 + 1) * abi.pointerBytes);
          if (length === 0) continue;
          const count = file.node.backing.read(file.position, bytes().subarray(pointer, pointer + length));
          file.position += count;
          total += count;
          if (count < length) break;
        }
        abi.writeSize(view(), readPointer, total);
        return ERRNO.SUCCESS;
      }),
    fd_write: (fd: number, iovs: number, iovsLength: number, writtenPointer: number) =>
      guard(() => {
        const file = fd > 2 ? files.get(fd) : undefined;
        if (fd > 2 && !file) return ERRNO.BADF;
        if (file && file.node.kind !== "file") return ERRNO.ISDIR;
        const node = file?.node as FileNode | undefined;
        if (node && file) {
          vfs.prepareWrite(node);
          if (file.append) file.position = node.backing.size();
        }
        let total = 0;
        for (let index = 0; index < iovsLength; index++) {
          const pointer = abi.readSize(view(), iovs + index * 2 * abi.pointerBytes);
          const length = abi.readSize(view(), iovs + (index * 2 + 1) * abi.pointerBytes);
          if (length === 0) continue;
          const data = bytes().subarray(pointer, pointer + length);
          if (node && file) {
            node.backing.write(file.position, data);
            file.position += length;
          } else {
            emitOutput(decoder.decode(data));
          }
          total += length;
        }
        abi.writeSize(view(), writtenPointer, total);
        return ERRNO.SUCCESS;
      }),
    fd_readdir: (fd: number, buffer: number, bufferLength: number, cookie: bigint, usedPointer: number) =>
      guard(() => {
        const path = fd === PREOPEN_FD ? "" : files.get(fd)?.path;
        if (path === undefined) return ERRNO.BADF;
        const entries = vfs.list(path);
        const target = bytes();
        const data = view();
        let used = 0;
        for (let index = Number(cookie); index < entries.length && used < bufferLength; index++) {
          const [name, node] = entries[index];
          const encoded = encoder.encode(name);
          const entry = new Uint8Array(24 + encoded.length);
          const entryView = new DataView(entry.buffer);
          entryView.setBigUint64(0, BigInt(index + 1), true);
          entryView.setBigUint64(8, 0n, true);
          entryView.setUint32(16, encoded.length, true);
          entryView.setUint8(20, node.kind === "dir" ? FILETYPE_DIRECTORY : FILETYPE_REGULAR_FILE);
          entry.set(encoded, 24);
          const count = Math.min(entry.length, bufferLength - used);
          target.set(entry.subarray(0, count), buffer + used);
          used += count;
        }
        abi.writeSize(data, usedPointer, used);
        return ERRNO.SUCCESS;
      }),

    path_open: (
      fd: number,
      _dirFlags: number,
      pathPointer: number,
      pathLength: number,
      openFlags: number,
      _rightsBase: bigint,
      _rightsInheriting: bigint,
      fdFlags: number,
      openedPointer: number,
    ) =>
      guard(() => {
        const path = resolve(fd, pathPointer, pathLength);
        if (path === null) return ERRNO.BADF;
        const node = vfs.open(path, {
          create: (openFlags & OFLAGS_CREAT) !== 0,
          exclusive: (openFlags & OFLAGS_EXCL) !== 0,
          truncate: (openFlags & OFLAGS_TRUNC) !== 0,
          directory: (openFlags & OFLAGS_DIRECTORY) !== 0,
        });
        const opened = nextFd++;
        files.set(opened, { node, path, position: 0, append: (fdFlags & FDFLAGS_APPEND) !== 0 });
        view().setUint32(openedPointer, opened, true);
        return ERRNO.SUCCESS;
      }),
    path_filestat_get: (fd: number, _flags: number, pathPointer: number, pathLength: number, pointer: number) =>
      guard(() => {
        const path = resolve(fd, pathPointer, pathLength);
        if (path === null) return ERRNO.BADF;
        const node = vfs.lookup(path);
        if (!node) return ERRNO.NOENT;
        writeFilestat(pointer, node);
        return ERRNO.SUCCESS;
      }),
    path_filestat_set_times: () => ERRNO.SUCCESS,
    path_create_directory: (fd: number, pathPointer: number, pathLength: number) =>
      guard(() => {
        const path = resolve(fd, pathPointer, pathLength);
        if (path === null) return ERRNO.BADF;
        vfs.mkdir(path);
        return ERRNO.SUCCESS;
      }),
    path_remove_directory: (fd: number, pathPointer: number, pathLength: number) =>
      guard(() => {
        const path = resolve(fd, pathPointer, pathLength);
        if (path === null) return ERRNO.BADF;
        vfs.rmdir(path);
        return ERRNO.SUCCESS;
      }),
    path_unlink_file: (fd: number, pathPointer: number, pathLength: number) =>
      guard(() => {
        const path = resolve(fd, pathPointer, pathLength);
        if (path === null) return ERRNO.BADF;
        vfs.unlink(path);
        return ERRNO.SUCCESS;
      }),
    path_rename: (fd: number, fromPointer: number, fromLength: number, toFd: number, toPointer: number, toLength: number) =>
      guard(() => {
        const from = resolve(fd, fromPointer, fromLength);
        const to = resolve(toFd, toPointer, toLength);
        if (from === null || to === null) return ERRNO.BADF;
        vfs.rename(from, to);
        return ERRNO.SUCCESS;
      }),
    path_readlink: () => ERRNO.INVAL,
    path_symlink: () => ERRNO.NOSYS,
    path_link: () => ERRNO.NOSYS,
  };
  return hostFunctions(api as unknown as Record<string, (...args: never[]) => number>, abi);
}
