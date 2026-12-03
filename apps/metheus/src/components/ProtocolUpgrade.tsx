import { useEffect, useRef, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Spinner } from "@/components/ui/spinner";
import { protocolVersion, type ProtocolMismatch } from "../lib/daemonProtocol.ts";
import { getShell } from "../lib/shell.ts";

export function ProtocolUpgrade({ mismatch, local, checking, localError, retry }: {
  mismatch: ProtocolMismatch;
  local: boolean;
  checking: boolean;
  localError: string;
  retry: () => Promise<void>;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus(); }, []);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const olderApp = mismatch.daemonVersion > protocolVersion;

  async function recover() {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      if (!olderApp) {
        await retry();
        return;
      }
      const updates = getShell().updates;
      setStatus("Checking for a Metheus update…");
      const update = await updates.check();
      if (!update.available) {
        setStatus("No Metheus update is available yet.");
        return;
      }
      setStatus("Installing the Metheus update…");
      await updates.download();
      await updates.restart();
    } catch (cause) {
      setStatus("");
      setError(cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "Could not complete the upgrade.");
    } finally {
      setBusy(false);
    }
  }

  return <main className="grid min-h-dvh place-items-center bg-muted/35 p-4 sm:p-8">
    <Card className="w-full max-w-lg" aria-labelledby="upgrade-title">
      <CardHeader>
        <CardTitle><h1 ref={heading} id="upgrade-title" tabIndex={-1}>{olderApp ? "Update Metheus" : "Update the Agent Daemon"}</h1></CardTitle>
        <CardDescription>
          {olderApp ? "Install the latest Metheus update to connect to this Agent Daemon."
            : local ? "Stop the running Agent Daemon so Metheus can start the bundled version."
              : "Install a compatible version of metheus-agent-daemon on the host, then restart the service."}
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <p className="break-all text-muted-foreground">{new URL(mismatch.baseUrl).host}</p>
        <dl className="grid grid-cols-[1fr_auto] gap-x-6 gap-y-1">
          <dt>Metheus</dt><dd>Protocol {protocolVersion}</dd>
          <dt>Agent Daemon</dt><dd>Protocol {mismatch.daemonVersion}</dd>
        </dl>
        {status && <p role="status" className="text-muted-foreground">{status}</p>}
        {(error || localError) && <Alert variant="destructive"><AlertDescription>{error || localError}</AlertDescription></Alert>}
      </CardContent>
      <CardFooter>
        <Button disabled={busy || checking} onClick={() => void recover()}>
          {(busy || checking) && <Spinner data-icon="inline-start" />}
          {olderApp ? "Check for updates" : "Check again"}
        </Button>
      </CardFooter>
    </Card>
  </main>;
}
