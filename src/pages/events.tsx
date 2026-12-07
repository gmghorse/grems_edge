import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  ArrowsClockwiseIcon,
  CalendarDotsIcon,
  CheckCircleIcon,
  InfoIcon,
  WarningCircleIcon,
} from "@phosphor-icons/react";
import { PageHeader, MetricCard, SectionTitle } from "@/components/PageHeader";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Pagination,
  PaginationContent,
  PaginationItem,
} from "@/components/ui/pagination";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

type EventRecord = {
  id: string;
  occurred_at: string;
  kind: "warning" | "success" | "info";
  title: string;
  detail: string;
  source: string;
};

type EventPage = {
  events: EventRecord[];
  total: number;
  warnings: number;
  has_more: boolean;
};

const DEFAULT_PAGE_SIZE = 10;
const PAGE_SIZE_OPTIONS = [10, 25, 30, 50, 100];
const icons = {
  warning: WarningCircleIcon,
  success: CheckCircleIcon,
  info: InfoIcon,
};

const parseDateInput = (value: string): Date | undefined => {
  if (!value) return undefined;
  const [year, month, day] = value.split("-").map(Number);
  return new Date(year, month - 1, day);
};

const formatDateInput = (date: Date): string => {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
};

function DatePickerField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const selectedDate = parseDateInput(value);
  return (
    <div className="space-y-1">
      <p className="text-xs font-medium text-muted-foreground">{label}</p>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <Button
              type="button"
              variant="outline"
              className="w-full justify-start text-left font-normal sm:w-48"
            />
          }
        >
          <CalendarDotsIcon />
          {selectedDate ? (
            selectedDate.toLocaleDateString()
          ) : (
            <span className="text-muted-foreground">Choose date</span>
          )}
        </PopoverTrigger>
        <PopoverContent className="w-auto p-0" align="start">
          <Calendar
            mode="single"
            selected={selectedDate}
            onSelect={(date) => {
              onChange(date ? formatDateInput(date) : "");
              setOpen(false);
            }}
          />
          {value && (
            <div className="border-t p-2">
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="w-full"
                onClick={() => {
                  onChange("");
                  setOpen(false);
                }}
              >
                Clear date
              </Button>
            </div>
          )}
        </PopoverContent>
      </Popover>
    </div>
  );
}

const formatEventTime = (value: string): string => {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return new Intl.DateTimeFormat(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(date);
};

export default function Events() {
  const [filter, setFilter] = useState("All events");
  const [fromDate, setFromDate] = useState("");
  const [toDate, setToDate] = useState("");
  const [events, setEvents] = useState<EventRecord[]>([]);
  const [pageSize, setPageSize] = useState(DEFAULT_PAGE_SIZE);
  const [total, setTotal] = useState(0);
  const [warnings, setWarnings] = useState(0);
  const [pageIndex, setPageIndex] = useState(0);
  const [isLoading, setIsLoading] = useState(true);
  const [isLive, setIsLive] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const requestVersion = useRef(0);

  const loadPage = async (requestedPage: number, liveRefresh = false) => {
    if (fromDate && toDate && fromDate > toDate) {
      requestVersion.current += 1;
      setEvents([]);
      setTotal(0);
      setWarnings(0);
      setError("Start date must be on or before end date.");
      setIsLoading(false);
      return;
    }
    const version = liveRefresh
      ? requestVersion.current
      : ++requestVersion.current;
    if (!liveRefresh) {
      setIsLoading(true);
      setError(null);
    }
    try {
      const page = await invoke<EventPage>("load_events", {
        fromDate: fromDate || null,
        toDate: toDate || null,
        afterOccurredAt: null,
        afterSourceType: null,
        afterSourceId: null,
        offset: requestedPage * pageSize,
        limit: pageSize,
      });
      if (version !== requestVersion.current) return;
      setEvents(page.events);
      setTotal(page.total);
      setWarnings(page.warnings);
    } catch (loadError) {
      if (version === requestVersion.current) {
        setError(`Could not load events: ${String(loadError)}`);
      }
    } finally {
      if (!liveRefresh && version === requestVersion.current) {
        setIsLoading(false);
      }
    }
  };

  useEffect(() => {
    void loadPage(pageIndex);
  }, [fromDate, toDate, pageIndex, pageSize]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const refreshCurrentPage = async () => {
      const version = requestVersion.current;
      try {
        const page = await invoke<EventPage>("load_events", {
          fromDate: fromDate || null,
          toDate: toDate || null,
          afterOccurredAt: null,
          afterSourceType: null,
          afterSourceId: null,
          offset: pageIndex * pageSize,
          limit: pageSize,
        });
        if (disposed || version !== requestVersion.current) return;
        setEvents(page.events);
        setTotal(page.total);
        setWarnings(page.warnings);
      } catch (refreshError) {
        console.error("Could not refresh incoming events:", refreshError);
      }
    };

    void listen("events-updated", () => {
      void refreshCurrentPage();
    })
      .then((stopListening) => {
        if (disposed) {
          stopListening();
          return;
        }
        unlisten = stopListening;
        setIsLive(true);
      })
      .catch((listenError) => {
        console.error("Could not subscribe to live events:", listenError);
        setIsLive(false);
      });

    return () => {
      disposed = true;
      unlisten?.();
      setIsLive(false);
    };
  }, [fromDate, toDate, pageIndex, pageSize]);

  const totalPages = Math.max(1, Math.ceil(total / pageSize));
  const pageNumbers = Array.from(
    { length: totalPages },
    (_, index) => index,
  ).filter(
    (index) =>
      index === 0 ||
      index === totalPages - 1 ||
      Math.abs(index - pageIndex) <= 1,
  );

  const rows = useMemo(
    () =>
      events.filter(
        (event) =>
          filter === "All events" ||
          (filter === "Warnings"
            ? event.kind === "warning"
            : event.kind !== "warning"),
      ),
    [events, filter],
  );

  return (
    <main className="mx-auto w-full max-w-6xl space-y-7 p-4 sm:p-6 lg:p-8">
      <PageHeader
        eyebrow="System activity"
        title="Events"
        description="A timeline of charger, access, and edge server activity."
        action={
          <Button
            variant="outline"
            onClick={() => void loadPage(pageIndex)}
            disabled={isLoading}
          >
            <ArrowsClockwiseIcon /> Refresh events
          </Button>
        }
      />
      {error && (
        <div
          role="alert"
          className="rounded-xl border border-destructive/30 bg-destructive/5 px-4 py-3 text-sm text-destructive"
        >
          {error}
        </div>
      )}
      <section className="grid gap-4 sm:grid-cols-3">
        <MetricCard
          label="Events in range"
          value={String(total)}
          detail="Matching the selected dates"
        />
        <MetricCard
          label="Warnings"
          value={String(warnings)}
          detail="In the selected date range"
        />
        <MetricCard
          label="Current page"
          value={`${pageIndex + 1} of ${totalPages}`}
          detail={`${events.length} events shown on this page`}
        />
      </section>
      <section className="rounded-xl border p-5 sm:p-6">
        <SectionTitle
          title="Recent activity"
          detail="Newest events appear first"
        />
        <div className="mt-5 flex flex-col gap-3 sm:flex-row sm:items-end">
          <DatePickerField
            label="From date"
            value={fromDate}
            onChange={(value) => {
              setPageIndex(0);
              setFromDate(value);
            }}
          />
          <DatePickerField
            label="To date"
            value={toDate}
            onChange={(value) => {
              setPageIndex(0);
              setToDate(value);
            }}
          />
          {(fromDate || toDate) && (
            <Button
              variant="ghost"
              onClick={() => {
                setPageIndex(0);
                setFromDate("");
                setToDate("");
              }}
            >
              Clear dates
            </Button>
          )}
          <span className="inline-flex items-center gap-2 pb-1 text-xs text-muted-foreground sm:ml-auto">
            <span
              className={`size-2 rounded-full ${isLive ? "bg-primary" : "bg-muted-foreground/40"}`}
            />
            {isLive ? "Live updates on" : "Connecting to live updates…"}
          </span>
        </div>
        <div className="mt-5 flex gap-2">
          {["All events", "Warnings", "Activity"].map((item) => (
            <Button
              key={item}
              size="sm"
              variant={filter === item ? "default" : "outline"}
              onClick={() => setFilter(item)}
            >
              {item}
            </Button>
          ))}
        </div>
        <div className="mt-3 divide-y">
          {rows.map((event) => {
            const Icon = icons[event.kind];
            return (
              <article key={event.id} className="flex gap-4 py-5">
                <span
                  className={`mt-0.5 flex size-10 shrink-0 items-center justify-center rounded-xl ${event.kind === "warning" ? "bg-orange-500/10 text-orange-600" : event.kind === "success" ? "bg-primary/10 text-primary" : "bg-muted text-muted-foreground"}`}
                >
                  <Icon size={20} weight="fill" />
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-col justify-between gap-1 sm:flex-row">
                    <h3 className="text-sm font-medium">{event.title}</h3>
                    <time
                      dateTime={event.occurred_at}
                      className="text-xs text-muted-foreground"
                    >
                      {formatEventTime(event.occurred_at)}
                    </time>
                  </div>
                  <p className="mt-1 text-sm text-muted-foreground">
                    {event.detail}
                  </p>
                  <p className="mt-2 text-xs text-muted-foreground">
                    {event.source}
                  </p>
                </div>
              </article>
            );
          })}
          {!isLoading && rows.length === 0 && !error && (
            <p className="py-10 text-center text-sm text-muted-foreground">
              No events found for these dates.
            </p>
          )}
        </div>
        <div className="border-t pt-4">
          {isLoading && (
            <p className="mb-3 text-center text-sm text-muted-foreground">
              Loading events…
            </p>
          )}
          <Pagination className="flex-col gap-3 sm:flex-row sm:justify-between">
            <div className="flex flex-col items-center gap-3 sm:flex-row">
              <label className="flex items-center gap-2 text-xs text-muted-foreground">
                Events per page
                <Select
                  value={String(pageSize)}
                  onValueChange={(value) => {
                    if (!value) return;
                    setPageIndex(0);
                    setPageSize(Number(value));
                  }}
                >
                  <SelectTrigger className="w-20" aria-label="Events per page">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent align="start">
                    {PAGE_SIZE_OPTIONS.map((size) => (
                      <SelectItem key={size} value={String(size)}>
                        {size}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </label>
              <p className="text-center text-xs text-muted-foreground">
                {total === 0
                  ? "No events"
                  : `Showing ${pageIndex * pageSize + 1}–${pageIndex * pageSize + events.length} of ${total}`}
              </p>
            </div>
            <PaginationContent className="flex-wrap justify-center">
              <PaginationItem>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={pageIndex === 0 || isLoading}
                  onClick={() => setPageIndex((page) => Math.max(0, page - 1))}
                >
                  Previous
                </Button>
              </PaginationItem>
              {pageNumbers.flatMap((page, index) => {
                const previous = pageNumbers[index - 1];
                const items = [];
                if (previous !== undefined && page - previous > 1) {
                  items.push(
                    <PaginationItem key={`ellipsis-${page}`} aria-hidden="true">
                      <span className="flex size-8 items-center justify-center text-muted-foreground">
                        …
                      </span>
                    </PaginationItem>,
                  );
                }
                items.push(
                  <PaginationItem key={`page-${page}`}>
                    <Button
                      type="button"
                      size="icon"
                      variant={page === pageIndex ? "outline" : "ghost"}
                      aria-current={page === pageIndex ? "page" : undefined}
                      aria-label={`Page ${page + 1}`}
                      disabled={isLoading}
                      onClick={() => setPageIndex(page)}
                    >
                      {page + 1}
                    </Button>
                  </PaginationItem>,
                );
                return items;
              })}
              <PaginationItem>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={pageIndex + 1 >= totalPages || isLoading}
                  onClick={() =>
                    setPageIndex((page) => Math.min(totalPages - 1, page + 1))
                  }
                >
                  Next
                </Button>
              </PaginationItem>
            </PaginationContent>
          </Pagination>
        </div>
      </section>
    </main>
  );
}
