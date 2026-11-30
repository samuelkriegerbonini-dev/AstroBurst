import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";
import { AlertTriangle, Copy, RefreshCw } from "lucide-react";
import { APP_VERSION } from "../utils/constants";

interface ErrorBoundaryProps {
  children: ReactNode;
}

type CopyState = "idle" | "copied" | "failed";

interface ErrorBoundaryState {
  hasError: boolean;
  error: Error | null;
  componentStack: string | null;
  copy: CopyState;
}

function errorDetailsText(error: Error | null, componentStack: string | null, version: string, userAgent: string): string {
  const name = error?.name || "Error";
  const message = error?.message || "Unknown error";
  return [
    `AstroBurst ${version}`,
    `User agent: ${userAgent}`,
    `${name}: ${message}`,
    "",
    "Stack:",
    error?.stack || "(none)",
    "",
    "Component stack:",
    componentStack?.trim() || "(none)",
  ].join("\n");
}

export default class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  constructor(props: ErrorBoundaryProps) {
    super(props);
    this.state = { hasError: false, error: null, componentStack: null, copy: "idle" };
  }

  static getDerivedStateFromError(error: Error): Partial<ErrorBoundaryState> {
    return { hasError: true, error, copy: "idle" };
  }

  componentDidCatch(error: Error, errorInfo: ErrorInfo) {
    console.error("AstroBurst Error:", error, errorInfo);
    this.setState({ componentStack: errorInfo.componentStack ?? null });
  }

  copyDetails = async () => {
    try {
      const text = errorDetailsText(this.state.error, this.state.componentStack, APP_VERSION, navigator.userAgent);
      await navigator.clipboard.writeText(text);
      this.setState({ copy: "copied" });
    } catch {
      this.setState({ copy: "failed" });
    }
  };

  render() {
    if (this.state.hasError) {
      return (
        <div className="flex flex-col items-center justify-center h-screen bg-zinc-950 text-zinc-50 gap-6">
          <div className="flex items-center gap-3 text-red-500">
            <AlertTriangle size={48} />
          </div>
          <h1 className="text-2xl font-semibold">Something went wrong</h1>
          <p className="text-zinc-400 text-center max-w-md">
            AstroBurst encountered an unexpected error. This might be a temporary
            issue. Try restarting the application.
          </p>
          <code className="text-xs text-zinc-500 font-mono bg-zinc-900 px-4 py-2 rounded-lg max-w-lg overflow-hidden text-ellipsis">
            {this.state.error?.message || "Unknown error"}
          </code>
          <div className="flex items-center gap-3">
            <button
              onClick={() => {
                this.setState({ hasError: false, error: null, componentStack: null, copy: "idle" });
                window.location.reload();
              }}
              className="ab-btn-primary"
            >
              <RefreshCw size={16} />
              Restart App
            </button>
            <button type="button" onClick={() => void this.copyDetails()} className="ab-btn-secondary">
              <Copy size={16} />
              Copy error details
            </button>
          </div>
          {this.state.copy === "copied" && <p role="status" className="text-xs text-zinc-400">Copied</p>}
          {this.state.copy === "failed" && <p role="status" className="text-xs text-red-300">Copy failed</p>}
        </div>
      );
    }

    return this.props.children;
  }
}
