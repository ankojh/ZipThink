// The emergency bypass, read from the server and shown on every signed-in page.
// What cannot be read is "unknown", never "off".

import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";

import { useSession } from "./SessionProvider";

export interface Bypass {
  enabled: boolean;
  revision: number;
  reason_code: string | null;
  actor: string | null;
  durable: boolean;
}

const PATH = "/zipthink/v1/bypass";
const EVERY_MS = 30_000;

interface Value {
  /** `null` while unknown. */
  bypass: Bypass | null;
  read(): Promise<void>;
}

const BypassContext = createContext<Value>({ bypass: null, read: async () => {} });

export const useBypass = () => useContext(BypassContext);

/** A switch that the server cannot read holds every request back, so it is on. */
export const isOn = (bypass: Bypass) => bypass.enabled || bypass.reason_code === "state_unreadable";

export function BypassProvider({ children }: { children: ReactNode }) {
  const { api } = useSession();
  const [bypass, setBypass] = useState<Bypass | null>(null);
  const asked = useRef(0);
  const read = useCallback(async () => {
    const mine = ++asked.current;
    let answer: Bypass | null = null;
    try {
      const data = await api.request<Partial<Bypass>>(PATH);
      if (typeof data.enabled === "boolean") answer = data as Bypass;
    } catch {
      // Unknown, as for an answer that does not read.
    }
    if (mine === asked.current) setBypass(answer);
  }, [api]);
  useEffect(() => {
    void read();
    const again = () => void read();
    const timer = setInterval(again, EVERY_MS);
    window.addEventListener("focus", again);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", again);
    };
  }, [read]);
  return <BypassContext value={{ bypass, read }}>{children}</BypassContext>;
}

export function BypassLine() {
  const { bypass } = useBypass();
  const on = bypass !== null && isOn(bypass);
  return (
    <p aria-live="polite" className={on ? "banner error" : "banner"}>
      {bypass === null
        ? "Emergency bypass: unknown. The gateway has not said whether it is on."
        : on
          ? "Emergency bypass: ON. Requests are sent to the provider unchanged."
          : "Emergency bypass: off."}
    </p>
  );
}
