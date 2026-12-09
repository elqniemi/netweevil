import { useEffect, useId, useRef, useState, type ReactNode, type RefObject } from "react";
import { Icon } from "./icons";

/**
 * Closes transient UI (a menu, a popover) on Escape and on a press outside
 * `ref` (pass `outside: false` for a panel that stays open while the map is
 * used). Escape is handled in the capture phase and stopped, so it closes
 * only the layer on top and does not also cancel a run or close Setup.
 */
export function useDismiss(ref: RefObject<HTMLElement | null>, open: boolean, onClose: () => void, options: { outside?: boolean } = {}) {
  const outside = options.outside ?? true;
  useEffect(() => {
    if (!open) return;
    const onPointer = (e: PointerEvent) => {
      if (outside && ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      onClose();
    };
    document.addEventListener("pointerdown", onPointer);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPointer);
      document.removeEventListener("keydown", onKey, true);
    };
    // `onClose` is read at call time; callers pass a fresh closure each render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ref, open, outside]);
}

export interface MenuItem {
  id: string;
  label: string;
  onSelect: () => void;
  disabled?: boolean;
  title?: string;
}

interface Props {
  /** Content of the button: a word, an icon, or both. */
  children: ReactNode;
  /** Accessible name when the button shows only an icon. */
  label?: string;
  title?: string;
  buttonClass?: string;
  items: MenuItem[];
  /** Id of the chosen item: the list becomes a single choice with a check mark. */
  selected?: string;
  /** Which edge of the button the list lines up with. */
  align?: "left" | "right";
}

/** A button that opens a short list of actions or one choice. Arrow keys move, Escape closes. */
export function Menu({ children, label, title, buttonClass = "btn btn-small", items, selected, align = "left" }: Props) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const buttonRef = useRef<HTMLButtonElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);
  const id = useId();
  const close = () => setOpen(false);
  useDismiss(rootRef, open, () => {
    close();
    buttonRef.current?.focus();
  });

  // Focus the chosen item (or the first) when the list opens.
  useEffect(() => {
    if (!open) return;
    const buttons = Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? []);
    (buttons.find((b) => b.getAttribute("aria-checked") === "true") ?? buttons[0])?.focus();
  }, [open]);

  const onListKey = (e: React.KeyboardEvent) => {
    const buttons = Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? []);
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    let next = -1;
    if (e.key === "ArrowDown") next = (at + 1) % buttons.length;
    else if (e.key === "ArrowUp") next = (at - 1 + buttons.length) % buttons.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = buttons.length - 1;
    else if (e.key === "Tab") close();
    if (next >= 0) {
      e.preventDefault();
      buttons[next]?.focus();
    }
  };

  const choice = selected !== undefined;
  return (
    <div className="menu" ref={rootRef}>
      <button
        ref={buttonRef}
        type="button"
        className={`${buttonClass}${open ? " is-active" : ""}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        aria-label={label}
        title={title}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" && !open) {
            e.preventDefault();
            setOpen(true);
          }
        }}
      >
        {children}
      </button>
      {open && (
        <ul id={id} ref={listRef} className={`menu-list${align === "right" ? " is-right" : ""}`} role="menu" aria-label={label ?? title} onKeyDown={onListKey}>
          {items.map((item) => (
            <li key={item.id} role="none">
              <button
                type="button"
                className="menu-item"
                role={choice ? "menuitemradio" : "menuitem"}
                aria-checked={choice ? item.id === selected : undefined}
                disabled={item.disabled}
                title={item.title}
                onClick={() => {
                  close();
                  buttonRef.current?.focus();
                  item.onSelect();
                }}
              >
                {choice && <span className="menu-check">{item.id === selected && <Icon name="check" />}</span>}
                {item.label}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
