import { type ReactNode, useLayoutEffect, useRef, useState } from "react";
import { animate } from "motion/react";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { motionTokens } from "../lib/motionTokens.ts";
import { Highlight, useCardRevision } from "./BotCardBoundary.tsx";
import { ArrowDown, ArrowUp, ArrowUpDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Input } from "@/components/ui/input";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { record, type ResolveBinding } from "../lib/botCardActions.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

const alignment = { start: "text-start", center: "text-center", end: "text-end" };
type Column = {
  field: string;
  label: string;
  format?: "text" | "number" | "percent" | "date" | "badge";
  align?: keyof typeof alignment;
  variant?: "default" | "secondary" | "outline" | "destructive";
};
type Row = Record<string, string | number | null>;
export type TableProps = { columns: Column[]; rows: Row[]; rowKey?: string; pageSize?: number; rowActions?: string[] };

export function validTable(props: Record<string, unknown>, resolve?: ResolveBinding): boolean {
  const { columns, rowKey } = props as Omit<TableProps, "rows">;
  if (columns.some(({ field, label }) => !field.trim() || !label.trim())) return false;
  if (!resolve) return true;
  const rows = resolve((props.rows as { "@path": string })["@path"]);
  const keys = new Set<string>();
  return Array.isArray(rows) && rows.every(item => {
    const row = record(item);
    if (!row) return false;
    if (rowKey) {
      const id = row[rowKey];
      if (typeof id !== "string" || !id.trim() || keys.has(id)) return false;
      keys.add(id);
    }
    return columns.every(({ field, format }) => {
      const value = row[field];
      if (!Object.hasOwn(row, field) || value == null) return true;
      if (format === "number" || format === "percent") return Number.isFinite(value);
      if (typeof value !== "string") return false;
      return format !== "date" || (/^\d{4}-\d\d-\d\d$/.test(value) && Number.isFinite(Date.parse(value))
        && new Date(value).toISOString().slice(0, 10) === value);
    });
  });
}

function cell(row: Row, field: string) {
  return Object.hasOwn(row, field) ? row[field] : undefined;
}

type Sort = { field: string; direction: "ascending" | "descending" };
type RowLayout = { top: number; height: number; cells: { text: string; width: number; className: string }[] };
export type TableView = {
  sort: Sort | undefined; page: number; query: string;
  rowKey: string | undefined; layout: Map<string, RowLayout> | undefined;
};

function TableFrame({ children, exits, order }: { children: ReactNode; exits: RowLayout[]; order: string }) {
  return <div className="relative">
    <Table>{children}</Table>
    {exits.length > 0 && <ExitingRows key={order} rows={exits} />}
  </div>;
}

// The old <tr> may already be gone. Keep just its geometry and displayed data
// cells, never an action, listener or reference into the discarded surface.
function ExitingRows({ rows }: { rows: RowLayout[] }) {
  const layer = useRef<HTMLDivElement>(null);
  const [done, setDone] = useState(false);
  useLayoutEffect(() => {
    const node = layer.current!;
    const fade = animate(1, 0, {
      duration: motionTokens.duration.normal, ease: motionTokens.ease.exit,
      onUpdate: opacity => { node.style.opacity = String(opacity); }, onComplete: () => setDone(true),
    });
    return () => fade.stop();
  }, []);
  if (done) return null;
  return <div ref={layer} inert aria-hidden="true" className="pointer-events-none absolute inset-0 overflow-x-clip text-sm">
    {rows.map(({ top, height, cells }, index) => <div key={index} style={{ top, height }} className="absolute flex items-center">
      {cells.map(({ text, width, className }, index) => <span key={index} className={className} style={{ width }}>{text}</span>)}
    </div>)}
  </div>;
}

export function BotCardTable({ columns, rows, rowKey, pageSize = 10, rowActions, renderAction, views, id }: TableProps & {
  renderAction: (id: string, itemKey: string) => ReactNode;
  views: Map<string, TableView>;
  id: string;
}) {
  const { locale } = useDisplayLanguage();
  const level = useMotionLevel();
  const { previous, revision } = useCardRevision("Table");
  const body = useRef<HTMLTableSectionElement>(null);
  const [exits, setExits] = useState<RowLayout[]>([]);
  const [sort, setSort] = useState(() => views.get(id)?.sort);
  const [page, setPage] = useState(() => views.get(id)?.page ?? 1);
  const [query, setQuery] = useState(() => views.get(id)?.query ?? "");
  const filterLabel = translate(locale, "conversation.card.table.filter");
  const number = new Intl.NumberFormat(locale);
  const percent = new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 2 });
  const date = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" });
  function format(value: string | number, column: Column) {
    switch (column.format) {
      case "number": return number.format(Number(value));
      case "percent": return percent.format(Number(value));
      case "date": return date.format(new Date(value));
      default: return String(value);
    }
  }

  const search = query.trim().toLocaleLowerCase(locale);
  // Capture identity before changing the display order. Unkeyed rows have no action target.
  const records = rows.map((row, index) => ({ row, key: rowKey ? row[rowKey] : index }))
    .filter(({ row }) => !search || columns.some(column => {
      const value = cell(row, column.field);
      return value != null && (String(value).toLocaleLowerCase(locale).includes(search)
        || format(value, column).toLocaleLowerCase(locale).includes(search));
    }));
  const column = sort && columns.find(column => column.field === sort.field);
  if (sort && column) {
    const collator = new Intl.Collator(locale);
    records.sort((left, right) => {
      const a = cell(left.row, column.field);
      const b = cell(right.row, column.field);
      if (a == null || b == null) return Number(a == null) - Number(b == null);
      const order = typeof a === "number" && typeof b === "number" ? a - b : collator.compare(String(a), String(b));
      return sort.direction === "ascending" ? order : -order;
    });
  }
  const pages = Math.max(1, Math.ceil(records.length / pageSize));
  const current = Math.min(page, pages);
  const visible = records.slice((current - 1) * pageSize, current * pageSize);
  const order = JSON.stringify(visible.map(({ key }) => key));
  const [initialOrder] = useState(order);
  const [oldRows, clearOldRows] = useState(() => rowKey && previous?.rowKey === rowKey
    ? new Map(previous.rows.map(row => [row[rowKey], row])) : undefined);
  function displayed(row: Row, column: Column) {
    const value = cell(row, column.field);
    return value == null ? "—" : format(value, column);
  }
  useLayoutEffect(() => {
    const last = views.get(id);
    if (initialOrder !== order) clearOldRows(undefined);
    const layout = rowKey && level !== "off" ? new Map<string, RowLayout>() : undefined;
    views.set(id, { sort: column ? sort : undefined, query, page: current, rowKey, layout });
    if (!layout) {
      setExits(rows => rows.length ? [] : rows);
      return;
    }
    const elements = [...body.current!.querySelectorAll("tr")];
    for (const row of elements) {
      const cells = [...row.querySelectorAll("td")].slice(0, columns.length).map(cell => ({
        text: cell.textContent ?? "", width: cell.offsetWidth, className: cell.className,
      }));
      layout.set(row.dataset.record!, { top: row.offsetTop, height: row.offsetHeight, cells });
    }
    const before = last?.layout;
    if (!before || last.rowKey !== rowKey) return;
    const removed = [...before].filter(([key]) => !layout.has(key)).map(([, row]) => row);
    setExits(rows => !removed.length && !rows.length ? rows : removed);
    const moving = elements.flatMap(node => {
      const key = node.dataset.record!;
      const old = before.get(key);
      const delta = old && old.top - layout.get(key)!.top;
      if (old && (!delta || level !== "full")) return [];
      return [{ node, delta }];
    });
    if (!moving.length) return;
    const update = (t: number) => {
      for (const { node, delta } of moving) {
        if (delta) node.style.transform = t === 1 ? "" : `translateY(${delta * (1 - t)}px)`;
        else node.style.opacity = t === 1 ? "" : String(t);
      }
    };
    update(0);
    const movement = animate(0, 1, { duration: motionTokens.duration.normal, ease: motionTokens.ease.enter, onUpdate: update });
    return () => { movement.stop(); update(1); };
  }, [views, id, column, columns, sort, query, current, initialOrder, order, rowKey, level, revision]);
  const focus = (control: string, field?: string) => JSON.stringify([id, control, field]);
  return <div className="flex min-w-0 max-w-full flex-col gap-2">
    {rows.length > 0 && <div className="flex flex-wrap items-center gap-2">
      <Input data-card-focus={focus("search")} type="search" className="min-w-0 flex-1 basis-36" aria-label={filterLabel} placeholder={filterLabel} value={query}
        onInput={event => { setQuery(event.currentTarget.value); setPage(1); }}
        onKeyDown={event => {
          if (event.key === "Escape" && query) {
            event.preventDefault();
            event.stopPropagation();
            setQuery("");
            setPage(1);
          }
        }} />
      <Button type="button" size="sm" variant="outline" data-card-focus={focus("reset")} disabled={!column && !query && current === 1}
        onClick={() => { setSort(undefined); setQuery(""); setPage(1); }}>
        {translate(locale, "conversation.card.table.reset")}
      </Button>
    </div>}
    <TableFrame exits={level === "off" ? [] : exits} order={order}>
      <TableHeader><TableRow>
        {columns.map((column, index) => {
          const direction = sort?.field === column.field ? sort.direction : undefined;
          const Icon = direction === "ascending" ? ArrowUp : direction === "descending" ? ArrowDown : ArrowUpDown;
          return <TableHead key={index} scope="col" aria-sort={direction} className={alignment[column.align ?? "start"]}>
            {rows.length === 0 ? column.label : <Button data-card-focus={focus("sort", column.field)} type="button" variant="ghost" size="sm" onClick={() => {
              setSort({ field: column.field, direction: direction === "ascending" ? "descending" : "ascending" });
              setPage(1);
            }}>{column.label}<Icon data-icon="inline-end" aria-hidden="true" /></Button>}
          </TableHead>;
        })}
        {rowActions && <TableHead scope="col">{translate(locale, "conversation.card.table.actions")}</TableHead>}
      </TableRow></TableHeader>
      <TableBody ref={body}>
        {visible.map(({ row, key }) => <TableRow key={key} data-record={rowKey ? key : undefined}>
          {columns.map((column, position) => {
            const value = cell(row, column.field);
            const old = order === initialOrder && oldRows?.get(key);
            const oldColumn = old && previous?.columns.find(item => item.field === column.field);
            const text = displayed(row, column);
            const changed = old && oldColumn && displayed(old, oldColumn) !== text;
            const content = value != null && column.format === "badge" ? <Badge variant={column.variant}>{value}</Badge> : text;
            return <TableCell key={position} className={alignment[column.align ?? "start"]}>
              {changed ? <Highlight changed>{content}</Highlight> : content}
            </TableCell>;
          })}
          {rowActions && typeof key === "string" && <TableCell>
            <div className="flex flex-wrap gap-2">{rowActions.map(id => renderAction(id, key))}</div>
          </TableCell>}
        </TableRow>)}
      </TableBody>
    </TableFrame>
    {!records.length && <p role="status" className="text-sm text-muted-foreground">
      {translate(locale, rows.length ? "conversation.card.table.noMatches" : "conversation.card.table.empty")}
    </p>}
    {pages > 1 && <div className="flex flex-wrap items-center justify-between gap-2">
      <Button type="button" size="sm" variant="outline" data-card-focus={focus("previous")} disabled={current === 1} onClick={() => setPage(current - 1)}>
        {translate(locale, "conversation.card.table.previous")}
      </Button>
      <span role="status" className="text-xs tabular-nums">{translate(locale, "conversation.card.table.page", {
        page: number.format(current), pages: number.format(pages),
      })}</span>
      <Button type="button" size="sm" variant="outline" data-card-focus={focus("next")} disabled={current === pages} onClick={() => setPage(current + 1)}>
        {translate(locale, "conversation.card.table.next")}
      </Button>
    </div>}
    <p className="text-xs text-muted-foreground">{translate(locale, "conversation.card.table.more")}</p>
  </div>;
}
