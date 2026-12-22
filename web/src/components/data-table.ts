// Search → numeric sort → page, ported from https://21st.dev/@wensity/components/data-table
export type Column<Row> = {
  label: string;
  value?: (row: Row) => string | number;
  end?: boolean;
};

export type Sort = { column: number; direction: "ascending" | "descending" };

export function nextSort(previous: Sort | null, column: number): Sort | null {
  if (previous?.column !== column) return { column, direction: "ascending" };
  return previous.direction === "ascending" ? { column, direction: "descending" } : null;
}

const collator = new Intl.Collator("ru", { numeric: true, sensitivity: "base" });

export function tableRows<Row>(
  rows: Row[],
  columns: Column<Row>[],
  search: (row: Row) => string,
  query: string,
  sort: Sort | null,
) {
  const term = query.trim().toLowerCase();
  const filtered = term ? rows.filter(row => search(row).toLowerCase().includes(term)) : rows;
  const value = sort && columns[sort.column]?.value;
  if (!sort || !value) return filtered;
  return [...filtered].sort((a, b) => {
    const left = value(a), right = value(b);
    const order = typeof left === "number" && typeof right === "number"
      ? left - right
      : collator.compare(String(left), String(right));
    return sort.direction === "descending" ? -order : order;
  });
}

export function pageOf<Row>(rows: Row[], request: number, size: number) {
  const pages = Math.max(1, Math.ceil(rows.length / size));
  const page = Math.max(1, Math.min(request, pages));
  const start = (page - 1) * size;
  return { page, pages, start, items: rows.slice(start, start + size) };
}
