import { type ReactNode, useState } from "react";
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

type Sort = { index: number; direction: "ascending" | "descending" };

export function BotCardTable({ columns, rows, rowKey, pageSize = 10, rowActions, renderAction }: TableProps & {
  renderAction: (id: string, itemKey: string) => ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const [sort, setSort] = useState<Sort>();
  const [page, setPage] = useState(1);
  const [query, setQuery] = useState("");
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
  const column = sort && columns[sort.index];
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
  return <div className="flex min-w-0 max-w-full flex-col gap-2">
    {rows.length > 0 && <div className="flex flex-wrap items-center gap-2">
      <Input type="search" className="min-w-0 flex-1 basis-36" aria-label={filterLabel} placeholder={filterLabel} value={query}
        onInput={event => { setQuery(event.currentTarget.value); setPage(1); }}
        onKeyDown={event => {
          if (event.key === "Escape" && query) {
            event.preventDefault();
            event.stopPropagation();
            setQuery("");
            setPage(1);
          }
        }} />
      <Button type="button" size="sm" variant="outline" disabled={!sort && !query && current === 1}
        onClick={() => { setSort(undefined); setQuery(""); setPage(1); }}>
        {translate(locale, "conversation.card.table.reset")}
      </Button>
    </div>}
    <Table>
      <TableHeader><TableRow>
        {columns.map((column, index) => {
          const direction = sort?.index === index ? sort.direction : undefined;
          const Icon = direction === "ascending" ? ArrowUp : direction === "descending" ? ArrowDown : ArrowUpDown;
          return <TableHead key={index} scope="col" aria-sort={direction} className={alignment[column.align ?? "start"]}>
            {rows.length === 0 ? column.label : <Button type="button" variant="ghost" size="sm" onClick={() => {
              setSort({ index, direction: direction === "ascending" ? "descending" : "ascending" });
              setPage(1);
            }}>{column.label}<Icon data-icon="inline-end" aria-hidden="true" /></Button>}
          </TableHead>;
        })}
        {rowActions && <TableHead scope="col">{translate(locale, "conversation.card.table.actions")}</TableHead>}
      </TableRow></TableHeader>
      <TableBody>
        {visible.map(({ row, key }) => <TableRow key={key}>
          {columns.map((column, position) => {
            const value = cell(row, column.field);
            return <TableCell key={position} className={alignment[column.align ?? "start"]}>
              {value == null ? "—" : column.format === "badge"
                ? <Badge variant={column.variant}>{value}</Badge> : format(value, column)}
            </TableCell>;
          })}
          {rowActions && typeof key === "string" && <TableCell>
            <div className="flex flex-wrap gap-2">{rowActions.map(id => renderAction(id, key))}</div>
          </TableCell>}
        </TableRow>)}
      </TableBody>
    </Table>
    {!records.length && <p role="status" className="text-sm text-muted-foreground">
      {translate(locale, rows.length ? "conversation.card.table.noMatches" : "conversation.card.table.empty")}
    </p>}
    {pages > 1 && <div className="flex flex-wrap items-center justify-between gap-2">
      <Button type="button" size="sm" variant="outline" disabled={current === 1} onClick={() => setPage(current - 1)}>
        {translate(locale, "conversation.card.table.previous")}
      </Button>
      <span role="status" className="text-xs tabular-nums">{translate(locale, "conversation.card.table.page", {
        page: number.format(current), pages: number.format(pages),
      })}</span>
      <Button type="button" size="sm" variant="outline" disabled={current === pages} onClick={() => setPage(current + 1)}>
        {translate(locale, "conversation.card.table.next")}
      </Button>
    </div>}
    <p className="text-xs text-muted-foreground">{translate(locale, "conversation.card.table.more")}</p>
  </div>;
}
