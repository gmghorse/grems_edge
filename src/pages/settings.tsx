import {useEffect, useState} from "react";
import {invoke} from "@tauri-apps/api/core";
import {ArrowClockwiseIcon, CheckIcon, FloppyDiskIcon, HardDrivesIcon, PaintBrushIcon, WifiHighIcon} from "@phosphor-icons/react";
import {PageHeader, SectionTitle} from "@/components/PageHeader";
import {Button} from "@/components/ui/button";
import {Switch} from "@/components/ui/switch";
import {Slider} from "@/components/ui/slider";
import {Input} from "@/components/ui/input";

const ToggleRow = ({title, detail, checked, onChange}: {title: string; detail: string; checked: boolean; onChange: (value: boolean) => void}) => <div className="flex items-center justify-between gap-4 py-4"><div><p className="text-sm font-medium">{title}</p><p className="mt-1 text-xs text-muted-foreground">{detail}</p></div><Switch checked={checked} onCheckedChange={onChange}/></div>;
export default function Settings() {
    const [saved, setSaved] = useState(false);
    const [cloudAddress, setCloudAddress] = useState("");
    const [readingInterval, setReadingInterval] = useState("5");
    const [pricePerKwh, setPricePerKwh] = useState("");
    const [allowOfflineAuthorization, setAllowOfflineAuthorization] = useState(false);
    const [heartbeatInterval, setHeartbeatInterval] = useState("300");
    const [meterInterval, setMeterInterval] = useState("60");
    const [error, setError] = useState("");
    useEffect(() => {
        void invoke<number | null>("get_price_per_kwh").then((minor) => {
            if (minor !== null) setPricePerKwh((minor / 100).toFixed(2));
        }).catch((reason) => setError(String(reason)));
        void invoke<number>("get_reading_interval").then((seconds) => setReadingInterval(String(seconds))).catch((reason) => setError(String(reason)));
        void invoke<boolean>("get_local_authorize_offline").then(setAllowOfflineAuthorization).catch((reason) => setError(String(reason)));
        void invoke<{heartbeat_interval: number; meter_interval: number}>("get_charger_settings").then((settings) => {
            setHeartbeatInterval(String(settings.heartbeat_interval));
            setMeterInterval(String(settings.meter_interval));
        }).catch((reason) => setError(String(reason)));
        void invoke<string>("get_cloud_address").then(async (address) => {
            const previous = localStorage.getItem("grems-edge-cloud-address");
            if (!address && previous) {
                await invoke("set_cloud_address", {address: previous});
                setCloudAddress(previous);
                localStorage.removeItem("grems-edge-cloud-address");
            } else {
                setCloudAddress(address);
            }
        }).catch((reason) => setError(String(reason)));
    }, []);
    const saveSettings = async () => {
        try {
            const seconds = Number(readingInterval);
            if (!Number.isInteger(seconds) || seconds < 1 || seconds > 3600) {
                setError("Enter a whole number from 1 to 3600 seconds.");
                setSaved(false);
                return;
            }
            if (pricePerKwh && (!/^\d+(\.\d{1,2})?$/.test(pricePerKwh) || Number(pricePerKwh) <= 0 || Number(pricePerKwh) > 90_000_000_000)) {
                setError("Enter a positive price with up to two decimal places.");
                setSaved(false);
                return;
            }
            await invoke("set_cloud_address", {address: cloudAddress});
            await invoke("set_reading_interval", {seconds});
            if (pricePerKwh) await invoke("set_price_per_kwh", {minor: Math.round(Number(pricePerKwh) * 100)});
            await invoke("set_local_authorize_offline", {enabled: allowOfflineAuthorization});
            await invoke("set_charger_settings", {heartbeatInterval: Number(heartbeatInterval), meterInterval: Number(meterInterval)});
            setCloudAddress(cloudAddress.trim());
            setError("");
            setSaved(true);
        } catch (reason) {
            setError(String(reason));
            setSaved(false);
        }
    };
    const restartApp = async () => {
        if (!window.confirm("Restart GREMS Edge now? Active connections will be closed.")) return;
        try {
            await invoke("restart_app");
        } catch (reason) {
            setError(String(reason));
        }
    };
    const [darkTheme, setDarkTheme] = useState(() => document.documentElement.classList.contains("dark"));
    const updateTheme = (enabled: boolean) => {
        document.documentElement.classList.toggle("dark", enabled);
        localStorage.setItem("grems-edge-theme", enabled ? "dark" : "light");
        setDarkTheme(enabled);
        setSaved(false);
    };
    return <main className="mx-auto w-full max-w-6xl space-y-7 p-4 sm:p-6 lg:p-8">
        <PageHeader eyebrow="Edge server" title="Settings" description="Configure this station and its local edge server." action={<Button onClick={saveSettings}><FloppyDiskIcon/> Save changes</Button>}/>
        {saved && <div className="flex items-center gap-2 rounded-xl border border-primary/30 bg-primary/5 px-4 py-3 text-sm text-primary"><CheckIcon/> Settings saved.</div>}
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
        <section className="grid gap-5 lg:grid-cols-2">
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><WifiHighIcon size={20}/></span><SectionTitle title="Station details" detail="Identity shown across the dashboard"/></div>
                <div className="mt-5 space-y-4">
                    <div><p className="text-sm font-medium">Station name</p><p className="mt-1 text-sm text-muted-foreground">Grems Demonstration Station</p></div>
                    <div><p className="text-sm font-medium">Station ID</p><p className="mt-1 font-mono text-sm text-muted-foreground">GR-ST-001</p></div>
                    <div><p className="text-sm font-medium">Location</p><p className="mt-1 text-sm text-muted-foreground">Lagos, Nigeria</p></div>
                </div>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><ArrowClockwiseIcon size={20}/></span><SectionTitle title="Application" detail="Restart the edge server and dashboard"/></div>
                <Button className="mt-5" variant="outline" onClick={restartApp}><ArrowClockwiseIcon/> Restart application</Button>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <SectionTitle title="Charger connection settings" detail="Applied to all chargers after they boot"/>
                <div className="mt-4 divide-y">
                    <label className="flex items-center justify-between gap-4 py-4 text-sm"><span>Heartbeat interval (seconds)</span><Input className="w-28" type="number" min={10} max={3600} value={heartbeatInterval} onChange={(event) => { setHeartbeatInterval(event.target.value); setSaved(false); }}/></label>
                    <label className="flex items-center justify-between gap-4 py-4 text-sm"><span>Meter reading interval (seconds)</span><Input className="w-28" type="number" min={1} max={3600} value={meterInterval} onChange={(event) => { setMeterInterval(event.target.value); setSaved(false); }}/></label>
                </div>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><HardDrivesIcon size={20}/></span><SectionTitle title="Offline charger access" detail="Authorization behavior for all chargers"/></div>
                <div className="mt-4 divide-y"><ToggleRow title="Allow offline RFID authorization" detail="Allow chargers to start RFID sessions while disconnected from the edge server." checked={allowOfflineAuthorization} onChange={(enabled) => { setAllowOfflineAuthorization(enabled); setSaved(false); }}/></div>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><HardDrivesIcon size={20}/></span><SectionTitle title="Edge server" detail="Local network and service health"/></div>
                <div className="mt-5 divide-y text-sm">
                    <div className="flex justify-between py-3"><span className="text-muted-foreground">Server status</span><span className="inline-flex items-center gap-2 font-medium text-primary"><span className="size-2 rounded-full bg-primary"/>Online</span></div>
                    <div className="flex justify-between py-3"><span className="text-muted-foreground">Software version</span><span className="font-mono">1.0.0</span></div>
                    <div className="flex justify-between py-3"><span className="text-muted-foreground">Last sync</span><span>Just now</span></div>
                    <div className="flex justify-between py-3"><span className="text-muted-foreground">Network</span><span>Ethernet · Connected</span></div>
                    <div className="flex flex-wrap justify-between gap-2 py-3"><span className="text-muted-foreground">OCPP listener</span><span className="font-mono">All interfaces · port 9000</span></div>
                </div>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><WifiHighIcon size={20}/></span><SectionTitle title="Cloud connection" detail="Configure the cloud WebSocket address"/></div>
                <label className="mt-5 block text-sm font-medium">
                    WebSocket address
                    <input className="mt-2 block w-full rounded-lg border border-input bg-background px-3 py-2 text-sm" placeholder="wss://cloud.example.com/edge" value={cloudAddress} onChange={(event) => { setCloudAddress(event.target.value); setSaved(false); }}/>
                </label>
                <div className="mt-5 space-y-2">
                    <label htmlFor="reading-interval" id="reading-interval-label" className="text-sm font-medium">Reading interval</label>
                    <div className="flex items-center gap-4">
                        <Slider className="flex-1" min={1} max={60} step={1}
                            value={Math.min(60, Math.max(1, Number(readingInterval) || 1))}
                            onValueChange={(value) => {
                                if (typeof value === "number") { setReadingInterval(String(value)); setSaved(false); }
                            }}
                            aria-label="Reading interval in seconds"
                        />
                        <Input id="reading-interval" className="w-24" type="number" min={1} max={3600} step={1}
                            value={readingInterval} onChange={(event) => { setReadingInterval(event.target.value); setSaved(false); }}/>
                        <span className="text-sm text-muted-foreground">sec</span>
                    </div>
                    <p className="text-xs text-muted-foreground">How often the edge sends readings to the cloud. Use the number field for values up to 3600 seconds.</p>
                </div>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary">₦</span><SectionTitle title="Charging price" detail="Station rate for locally started sessions"/></div>
                <label className="mt-5 block space-y-2 text-sm font-medium">
                    <span>Price per kWh (NGN)</span>
                    <Input type="number" min="0.01" step="0.01" placeholder="250.00" value={pricePerKwh}
                        onChange={(event) => { setPricePerKwh(event.target.value); setSaved(false); }}/>
                </label>
            </article>
            <article className="rounded-xl border p-5 sm:p-6">
                <div className="flex items-center gap-3"><span className="flex size-10 items-center justify-center rounded-xl bg-primary/10 text-primary"><PaintBrushIcon size={20}/></span><SectionTitle title="Appearance" detail="Choose how the dashboard looks"/></div>
                <div className="mt-4 divide-y"><ToggleRow title="Dark theme" detail="Use the dark color scheme throughout the app." checked={darkTheme} onChange={updateTheme}/></div>
            </article>
        </section>
    </main>;
}
