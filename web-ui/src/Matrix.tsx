/*
 * A matrix of crosspoints with headings on both sides. Only what is visible is rendered, so its size
 * doesn't matter much.
 */
import {
  createMemo,
  createSignal,
  For,
  onCleanup,
  onMount,
  Show,
  type JSX,
} from "solid-js";

const CELL = 28;
/** How long to touch a crosspoint for what Shift and a click do otherwise. */
const LONG_PRESS_MS = 500;
/** How far a finger may move meanwhile. */
const LONG_PRESS_TOLERANCE = 10;
/** Rendered beyond the visible area. */
const OVERSCAN = 4;

/**
 * A row or column is identified by a string, which makes for stable elements. That of a heading has
 * a slash, others must not.
 */
const isHeading = (key: string) => key.includes("/");

export type Heading = {
  /** What is collapsed. A group may have several headings, which are collapsed together. */
  id: string;
  name: string;
  /** Whether it is within another heading. */
  isGroup: boolean;
  /** The rows or columns below, including hidden ones. */
  members: string[];
};

export type Lines = {
  keys: string[];
  headings: Map<string, Heading>;
  /** The rows or columns below the heading of a group. */
  grouped: Set<string>;
};

export type Cell = {
  class: "" | "connected" | "connected warn" | "connected failed" | "warn" | "failed" | "pending" | "incompatible";
  symbol: string;
  /** What is going to happen to it. */
  mark?: "connect" | "disconnect";
  hint: string;
};

export type Position = { row: string; column: string };

/** The rows or columns and which of them are collapsed. */
export type Axis = {
  title: string;
  lines: Lines;
  collapsed: Set<string>;
  setCollapsed: (change: (all: Set<string>) => Set<string>) => void;
  /** The content of a heading that can't be collapsed, i.e. of a row or column with crosspoints. */
  heading: (key: string) => JSX.Element;
  tooltip: (key: string) => string | undefined;
};

type Props = {
  rows: Axis;
  columns: Axis;
  /** `null` if the row or column doesn't exist any more. */
  cell: (at: Position) => Cell | null;
  /** Describes a crosspoint for screen readers. */
  label: (at: Position) => string;
  /** The column that a row is connected to. */
  connectedTo: (row: string) => string | null | undefined;
  /** `extended` with Shift, or if a touch screen was pressed long. */
  onClick: (at: Position, extended: boolean) => void;
  onHover: (at: Position | null) => void;
};

const toggled = (all: Set<string>, id: string) => {
  const next = new Set(all);
  if (!next.delete(id)) {
    next.add(id);
  }
  return next;
};

const indexOf = (lines: Lines) =>
  new Map(lines.keys.map((key, i) => [key, i] as const));

export default function Matrix(props: Props) {
  const rowIndex = createMemo(() => indexOf(props.rows.lines));
  const columnIndex = createMemo(() => indexOf(props.columns.lines));
  const top = (row: string) => `${(rowIndex().get(row) ?? 0) * CELL}px`;
  const left = (column: string) =>
    `${(columnIndex().get(column) ?? 0) * CELL}px`;

  let viewport!: HTMLDivElement;
  const [area, setArea] = createSignal({ x: 0, y: 0, width: 0, height: 0 });
  const measure = () =>
    setArea({
      x: viewport.scrollLeft,
      y: viewport.scrollTop,
      width: viewport.clientWidth,
      height: viewport.clientHeight,
    });
  onMount(() => {
    const observer = new ResizeObserver(measure);
    observer.observe(viewport);
    onCleanup(() => observer.disconnect());
  });
  const visible = (keys: string[], offset: number, size: number) =>
    keys.slice(
      Math.max(0, Math.floor(offset / CELL) - OVERSCAN),
      Math.ceil((offset + size) / CELL) + OVERSCAN,
    );
  const visibleRows = createMemo(() =>
    visible(props.rows.lines.keys, area().y, area().height),
  );
  const visibleColumns = createMemo(() =>
    visible(props.columns.lines.keys, area().x, area().width),
  );

  const [hover, setHoverSignal] = createSignal<Position | null>(null);
  const setHover = (at: Position | null) => {
    setHoverSignal(at);
    props.onHover(at);
  };

  /** The touch that may become a long press. */
  let touch: { x: number; y: number; timer: number } | null = null;
  /** Whether the current touch was one, so that nothing else must come of it. */
  let wasLong = false;
  const endTouch = () => {
    clearTimeout(touch?.timer);
    touch = null;
  };
  onCleanup(endTouch);
  const press = (at: Position) => ({
    onPointerDown: (e: PointerEvent) => {
      endTouch();
      wasLong = false;
      if (e.pointerType !== "touch" || !e.isPrimary) {
        return;
      }
      const timer = window.setTimeout(() => {
        touch = null;
        wasLong = true;
        setHover(at);
        props.onClick(at, true);
      }, LONG_PRESS_MS);
      touch = { x: e.clientX, y: e.clientY, timer };
    },
    onPointerMove: (e: PointerEvent) => {
      if (
        touch &&
        Math.hypot(e.clientX - touch.x, e.clientY - touch.y) >
          LONG_PRESS_TOLERANCE
      ) {
        endTouch();
      }
    },
    onPointerUp: endTouch,
    // e.g. because of scrolling
    onPointerCancel: endTouch,
    onContextMenu: (e: MouseEvent) => {
      if (touch || wasLong) {
        e.preventDefault();
      }
    },
    onClick: (e: MouseEvent) => {
      // a keyboard has clicks without touches
      if (wasLong && e.detail > 0) {
        return;
      }
      props.onClick(at, e.shiftKey);
    },
  });

  /** The number of connections between two lines of which at least one is a heading. */
  const connections = ({ row, column }: Position) => {
    const members = (axis: Axis, key: string) =>
      axis.lines.headings.get(key)?.members ?? [key];
    const columns = new Set(members(props.columns, column));
    return members(props.rows, row).filter((key) => {
      const connected = props.connectedTo(key);
      return !!connected && columns.has(connected);
    }).length;
  };

  /** Then the lines below have the crosspoints. */
  const isExpanded = (axis: Axis, key: string) =>
    isHeading(key) &&
    !axis.collapsed.has(axis.lines.headings.get(key)?.id ?? "");

  const LineHeading = (heading: {
    axis: Axis;
    line: string;
    isHovered: boolean;
    style: JSX.CSSProperties;
  }) => {
    const group = () => heading.axis.lines.headings.get(heading.line);
    return (
      <div
        class="heading"
        classList={{
          device: group()?.isGroup === false,
          group: group()?.isGroup,
          grouped: heading.axis.lines.grouped.has(heading.line),
          hover: heading.isHovered,
        }}
        style={heading.style}
        title={group()?.name ?? heading.axis.tooltip(heading.line)}
      >
        <Show when={group()} fallback={heading.axis.heading(heading.line)}>
          {(it) => (
            <button
              aria-expanded={!heading.axis.collapsed.has(it().id)}
              onClick={() =>
                heading.axis.setCollapsed((all) => toggled(all, it().id))
              }
            >
              <span class="chevron" />
              <span class="name">{it().name}</span>
            </button>
          )}
        </Show>
      </div>
    );
  };

  return (
    <div
      class="matrix"
      ref={viewport}
      onScroll={measure}
      onMouseLeave={() => setHover(null)}
      style={{
        "--cell": `${CELL}px`,
        "--rows": props.rows.lines.keys.length,
        "--columns": props.columns.lines.keys.length,
      }}
    >
      <div class="corner">
        <span class="columns">{props.columns.title}</span>
        <span class="rows">{props.rows.title}</span>
      </div>
      <div class="column-headings">
        <For each={visibleColumns()}>
          {(key) => (
            <LineHeading
              axis={props.columns}
              line={key}
              isHovered={hover()?.column === key}
              style={{ left: left(key) }}
            />
          )}
        </For>
      </div>
      <div class="row-headings">
        <For each={visibleRows()}>
          {(key) => (
            <LineHeading
              axis={props.rows}
              line={key}
              isHovered={hover()?.row === key}
              style={{ top: top(key) }}
            />
          )}
        </For>
      </div>
      <div class="cells">
        {/* what is hovered may be gone or filtered out */}
        <Show when={rowIndex().has(hover()?.row ?? "")}>
          <div class="band row" style={{ top: top(hover()?.row ?? "") }} />
        </Show>
        <Show when={columnIndex().has(hover()?.column ?? "")}>
          <div
            class="band column"
            style={{ left: left(hover()?.column ?? "") }}
          />
        </Show>
        <For each={visibleRows()}>
          {(row) => (
            <For each={visibleColumns()}>
              {(column) => {
                const at = { row, column };
                const position = () => ({ top: top(row), left: left(column) });
                const enter = () => setHover(at);
                if (isHeading(row) || isHeading(column)) {
                  const count = createMemo(() =>
                    isExpanded(props.rows, row) ||
                    isExpanded(props.columns, column)
                      ? 0
                      : connections(at),
                  );
                  return (
                    <div
                      class="cell group"
                      style={position()}
                      onMouseEnter={enter}
                    >
                      {count() || ""}
                    </div>
                  );
                }
                const cell = createMemo(() => props.cell(at));
                return (
                  <button
                    class={`cell ${cell()?.class ?? ""} ${cell()?.mark ?? ""}`}
                    style={position()}
                    title={cell()?.hint}
                    aria-label={`${props.label(at)}. ${cell()?.hint ?? ""}`}
                    aria-pressed={cell()?.class.startsWith("connected")}
                    onMouseEnter={enter}
                    onFocus={enter}
                    {...press(at)}
                  >
                    {cell()?.symbol}
                  </button>
                );
              }}
            </For>
          )}
        </For>
      </div>
    </div>
  );
}
