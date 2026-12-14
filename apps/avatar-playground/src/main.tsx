import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { DefinitionError } from "@metheus/avatar";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import "./index.css";

const root = createRoot(document.getElementById("root")!);

// The catalog validates each definition at module load, before React can mount the inspector.
import("./Playground").then(({ App }) => {
  root.render(<StrictMode><App /></StrictMode>);
}).catch(error => {
  if (!(error instanceof DefinitionError)) throw error;
  root.render(
    <main className="mx-auto max-w-2xl p-6">
      <Alert variant="destructive">
        <AlertTitle>Avatar definition rejected</AlertTitle>
        <AlertDescription>
          <ul className="list-disc pl-4">
            {error.diagnostics.map((message, i) => <li key={i}>{message}</li>)}
          </ul>
        </AlertDescription>
      </Alert>
    </main>,
  );
});
