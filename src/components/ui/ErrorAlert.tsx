import { memo } from "react";
import { SMALL_BUTTON_CLASS } from "./uiClasses";

export interface ErrorAlertAction {
  label: string;
  onClick: () => void;
  busy?: boolean;
}

interface ErrorAlertProps {
  message: string | null;
  compact?: boolean;
  className?: string;
  action?: ErrorAlertAction;
}

function ErrorAlert({ message, compact = false, className, action }: ErrorAlertProps) {
  if (!message) return null;

  const classes = `ab-error-alert${compact ? " ab-error-alert-compact" : ""}${action ? " flex items-center gap-2" : ""}${className ? ` ${className}` : ""}`;

  if (action) {
    return (
      <div className={classes} role="alert">
        <span className="flex-1 min-w-0">{message}</span>
        <button
          type="button"
          className={`${SMALL_BUTTON_CLASS} shrink-0 aria-disabled:opacity-60 aria-disabled:cursor-wait`}
          onClick={action.busy ? undefined : action.onClick}
          aria-busy={action.busy || undefined}
          aria-disabled={action.busy || undefined}
        >
          {action.label}
        </button>
      </div>
    );
  }

  return (
    <div className={classes} role="alert">
      {message}
    </div>
  );
}

export default memo(ErrorAlert);
