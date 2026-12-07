import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  CalendarDotsIcon,
  KeyIcon,
  PlusIcon,
  ShieldCheckIcon,
  SlidersHorizontalIcon,
} from "@phosphor-icons/react";
import { PageHeader, MetricCard, SectionTitle } from "@/components/PageHeader";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { Calendar } from "@/components/ui/calendar";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Drawer,
  DrawerClose,
  DrawerContent,
  DrawerDescription,
  DrawerFooter,
  DrawerHeader,
  DrawerTitle,
} from "@/components/ui/drawer";
import type { Credential, CredentialDraft } from "@/types/credential";

type CredentialRecord = {
  id: string;
  id_tag: string;
  name: string;
  assigned_to: string;
  status: "Active" | "Revoked";
  expires_at: string | null;
  last_used_at: string | null;
};

type CredentialInput = {
  id_tag: string;
  name: string;
  assigned_to: string;
  status: "Active" | "Revoked";
  expires_at: string | null;
};

const formatLastUsed = (value: string | null): string => {
  if (!value) return "Never";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  const today = new Date();
  const isToday = date.toDateString() === today.toDateString();
  const formattedTime = new Intl.DateTimeFormat(undefined, {
    hour: "numeric",
    minute: "2-digit",
  }).format(date);
  return isToday
    ? `Today, ${formattedTime}`
    : new Intl.DateTimeFormat(undefined, {
        dateStyle: "medium",
        timeStyle: "short",
      }).format(date);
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

const mapCredential = (record: CredentialRecord): Credential => ({
  id: record.id,
  credentialId: record.id_tag,
  name: record.name,
  assigned: record.assigned_to || "Unassigned",
  lastUsed: formatLastUsed(record.last_used_at),
  status: record.status,
  expiresAt: record.expires_at,
});

const inputClass =
  "mt-2 block w-full rounded-lg border border-input bg-background px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:not-data-focus:outline-none data-focus:outline-2 data-focus:-outline-offset-2 data-focus:outline-ring";
const displayStatus = (credential: Credential) => credential.status;

export default function Access() {
  const [credentials, setCredentials] = useState<Credential[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [isSaving, setIsSaving] = useState(false);
  const [datePickerOpen, setDatePickerOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState("All credentials");
  const [drawerMode, setDrawerMode] = useState<"add" | "manage" | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [draft, setDraft] = useState<CredentialDraft | null>(null);

  const loadCredentials = async () => {
    setIsLoading(true);
    try {
      const records = await invoke<CredentialRecord[]>("load_credentials");
      setCredentials(records.map(mapCredential));
      setError(null);
    } catch (loadError) {
      setError(`Could not load credentials: ${String(loadError)}`);
    } finally {
      setIsLoading(false);
    }
  };

  useEffect(() => {
    void loadCredentials();
  }, []);

  const selectedCredential =
    credentials.find((credential) => credential.id === selectedId) ?? null;
  const rows = useMemo(
    () =>
      credentials.filter((credential) => {
        const status = displayStatus(credential);
        return tab === "All credentials" || status === tab;
      }),
    [credentials, tab],
  );
  const activeCount = credentials.filter(
    (credential) => displayStatus(credential) === "Active",
  ).length;
  const usedTodayCount = credentials.filter((credential) =>
    credential.lastUsed.startsWith("Today"),
  ).length;
  const revokedCount = credentials.filter(
    (credential) => credential.status === "Revoked",
  ).length;

  const openAdd = () => {
    setSelectedId(null);
    setDraft({
      name: "",
      credentialId: "",
      assigned: "",
      active: true,
      expiresAt: "",
    });
    setError(null);
    setDrawerMode("add");
  };
  const openManage = (credential: Credential) => {
    setSelectedId(credential.id);
    setDraft({
      name: credential.name,
      credentialId: credential.credentialId,
      assigned: credential.assigned,
      active: credential.status === "Active",
      expiresAt: credential.expiresAt?.slice(0, 10) ?? "",
    });
    setError(null);
    setDrawerMode("manage");
  };
  const closeDrawer = () => {
    setDrawerMode(null);
    setSelectedId(null);
    setDraft(null);
    setDatePickerOpen(false);
  };
  const saveCredential = async (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!draft || isSaving) return;
    const credentialId = draft.credentialId.trim();
    const name = draft.name.trim();
    if (!credentialId || !name) return;
    const input: CredentialInput = {
      id_tag: credentialId,
      name,
      assigned_to: draft.assigned.trim() || "Unassigned",
      status: draft.active ? "Active" : "Revoked",
      expires_at: draft.expiresAt || null,
    };
    setIsSaving(true);
    setError(null);
    try {
      if (drawerMode === "add") {
        await invoke("create_credential", { credential: input });
      } else if (selectedCredential) {
        await invoke("update_credential", {
          id: selectedCredential.id,
          credential: input,
        });
      }
      await loadCredentials();
      closeDrawer();
    } catch (saveError) {
      setError(`Could not save credential: ${String(saveError)}`);
    } finally {
      setIsSaving(false);
    }
  };

  return (
    <main className="mx-auto w-full max-w-6xl space-y-7 p-4 sm:p-6 lg:p-8">
      <PageHeader
        eyebrow="Station permissions"
        title="Access"
        description="Manage the credentials that can start a charging session."
        action={
          <Button onClick={openAdd}>
            <PlusIcon /> Add credential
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
          label="Total credentials"
          value={String(credentials.length)}
          detail="Registered at this station"
        />
        <MetricCard
          label="Used today"
          value={String(usedTodayCount)}
          detail="Credentials used today"
        />
        <MetricCard
          label="Active credentials"
          value={String(activeCount)}
          detail={`${revokedCount} revoked`}
        />
      </section>
      <section className="rounded-xl border p-5 sm:p-6">
        <div className="flex items-start gap-3">
          <span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary">
            <ShieldCheckIcon size={20} />
          </span>
          <SectionTitle
            title="Credential management"
            detail="Control who can charge at this station"
          />
        </div>
        <div className="mt-5 flex gap-2">
          {["All credentials", "Active", "Revoked"].map((filter) => (
            <Button
              key={filter}
              size="sm"
              variant={tab === filter ? "default" : "outline"}
              onClick={() => setTab(filter)}
            >
              {filter}
            </Button>
          ))}
        </div>
        <div className="mt-4 overflow-x-auto">
          <table className="w-full min-w-[680px] text-left text-sm">
            <thead className="text-xs text-muted-foreground">
              <tr className="border-b">
                <th className="py-3 font-medium">CREDENTIAL</th>
                <th className="py-3 font-medium">ASSIGNED TO</th>
                <th className="py-3 font-medium">LAST USED</th>
                <th className="py-3 font-medium">STATUS</th>
                <th>
                  <span className="sr-only">Manage</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((credential) => {
                const status = displayStatus(credential);
                return (
                  <tr key={credential.id} className="border-b last:border-0">
                    <td className="py-4">
                      <div className="flex items-center gap-3">
                        <span className="flex size-9 items-center justify-center rounded-lg bg-muted text-muted-foreground">
                          <KeyIcon size={17} />
                        </span>
                        <div>
                          <p className="font-medium">{credential.name}</p>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                            RFID card · •••• {credential.credentialId.slice(-4)}
                          </p>
                        </div>
                      </div>
                    </td>
                    <td className="py-4">{credential.assigned}</td>
                    <td className="py-4 text-muted-foreground">
                      {credential.lastUsed}
                    </td>
                    <td className="py-4">
                      <span
                        className={`rounded-full px-2.5 py-1 text-xs font-medium ${status === "Active" ? "bg-primary/10 text-primary" : status === "Revoked" ? "bg-muted text-muted-foreground" : "bg-orange-500/10 text-orange-600"}`}
                      >
                        {status}
                      </span>
                    </td>
                    <td className="py-4 text-right">
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => openManage(credential)}
                      >
                        <SlidersHorizontalIcon /> Manage
                      </Button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          {!isLoading && !error && rows.length === 0 && (
            <p className="py-10 text-center text-sm text-muted-foreground">
              {credentials.length === 0
                ? "No credentials have been added yet."
                : "No credentials in this view."}
            </p>
          )}
          {isLoading && (
            <p className="py-10 text-center text-sm text-muted-foreground">
              Loading credentials…
            </p>
          )}
        </div>
      </section>

      <Drawer
        open={drawerMode !== null}
        onOpenChange={(open) => {
          if (!open) closeDrawer();
        }}
        swipeDirection="right"
      >
        <DrawerContent className="w-[min(92vw,28rem)] border-l bg-background">
          {drawerMode && draft && (
            <form
              className="flex h-full min-h-0 flex-col"
              onSubmit={saveCredential}
            >
              <DrawerHeader className="px-6 pt-7">
                <p className="text-xs font-semibold uppercase tracking-[0.16em] text-primary">
                  Station permissions
                </p>
                <DrawerTitle className="mt-2 text-xl">
                  {drawerMode === "add"
                    ? "Add credential"
                    : "Manage credential"}
                </DrawerTitle>
                <DrawerDescription>
                  {drawerMode === "add"
                    ? "Add an RFID card credential."
                    : selectedCredential?.name}
                </DrawerDescription>
              </DrawerHeader>
              <div className="flex-1 space-y-5 overflow-y-auto px-6 py-6">
                <label className="block text-sm font-medium">
                  Credential name
                  <input
                    required
                    className={inputClass}
                    placeholder="e.g. Facilities team"
                    value={draft.name}
                    onChange={(event) =>
                      setDraft({ ...draft, name: event.target.value })
                    }
                  />
                </label>
                <label className="block text-sm font-medium">
                  Credential ID
                  <input
                    required
                    className={inputClass}
                    placeholder="Scan or enter the credential ID"
                    value={draft.credentialId}
                    onChange={(event) =>
                      setDraft({ ...draft, credentialId: event.target.value })
                    }
                  />
                </label>
                <label className="block text-sm font-medium">
                  Assigned to
                  <input
                    className={inputClass}
                    placeholder="Person, team, or visitor"
                    value={draft.assigned}
                    onChange={(event) =>
                      setDraft({ ...draft, assigned: event.target.value })
                    }
                  />
                </label>
                <div className="block text-sm font-medium">
                  <p>Expires on (optional)</p>
                  <Popover
                    open={datePickerOpen}
                    onOpenChange={setDatePickerOpen}
                  >
                    <PopoverTrigger
                      render={
                        <Button
                          type="button"
                          variant="outline"
                          className="mt-2 w-full justify-start text-left font-normal"
                        />
                      }
                    >
                      <CalendarDotsIcon />
                      {draft.expiresAt ? (
                        parseDateInput(draft.expiresAt)?.toLocaleDateString()
                      ) : (
                        <span className="text-muted-foreground">
                          Choose an expiry date
                        </span>
                      )}
                    </PopoverTrigger>
                    <PopoverContent className="w-auto p-0" align="start">
                      <Calendar
                        mode="single"
                        selected={parseDateInput(draft.expiresAt)}
                        onSelect={(date) => {
                          setDraft({
                            ...draft,
                            expiresAt: date ? formatDateInput(date) : "",
                          });
                          setDatePickerOpen(false);
                        }}
                      />
                      {draft.expiresAt && (
                        <div className="border-t p-2">
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="w-full"
                            onClick={() => {
                              setDraft({ ...draft, expiresAt: "" });
                              setDatePickerOpen(false);
                            }}
                          >
                            Clear expiry date
                          </Button>
                        </div>
                      )}
                    </PopoverContent>
                  </Popover>
                </div>
                <div className="flex items-center justify-between gap-4 rounded-xl border px-4 py-4">
                  <div>
                    <p className="text-sm font-medium">Credential active</p>
                    <p className="mt-1 text-xs text-muted-foreground">
                      Allow this credential to start charging sessions.
                    </p>
                  </div>
                  <Switch
                    checked={draft.active}
                    onCheckedChange={(active) => setDraft({ ...draft, active })}
                  />
                </div>
              </div>
              <DrawerFooter className="flex-row justify-end border-t px-6 py-4">
                <DrawerClose
                  render={<Button type="button" variant="outline" />}
                >
                  Cancel
                </DrawerClose>
                <Button type="submit" disabled={isSaving}>
                  {isSaving
                    ? "Saving…"
                    : drawerMode === "add"
                      ? "Add credential"
                      : "Save changes"}
                </Button>
              </DrawerFooter>
            </form>
          )}
        </DrawerContent>
      </Drawer>
    </main>
  );
}
