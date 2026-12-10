import { formatBytes } from "../engine/budget";
import { cancelJob } from "../state/engine";
import { dismissJob, type JobEntry } from "../state/store";
import { Icon } from "./icons";

function elapsed(job: JobEntry, now: number): string {
  const seconds = Math.max(0, Math.round(((job.finishedAt ?? now) - job.startedAt) / 1000));
  return seconds < 60 ? `${seconds} s` : `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
}

export function JobRow({ job, now }: { job: JobEntry; now: number }) {
  const memoryShare = job.ceilingBytes > 0 ? job.memoryBytes / job.ceilingBytes : 0;
  return (
    <li className={`job job-${job.state}`}>
      <div className="job-head">
        <span className="job-label">{job.label}</span>
        <span className="meta">{elapsed(job, now)}</span>
        {job.state === "running" && job.cancellable && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => cancelJob(job.id)}>
            Cancel
          </button>
        )}
        {job.state !== "running" && (
          <button type="button" className="icon-btn" aria-label="Remove from the list" onClick={() => dismissJob(job.id)}>
            <Icon name="close" size={14} />
          </button>
        )}
      </div>
      {job.state === "running" && (
        <>
          <div className="bar" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={job.percent ?? undefined}>
            <div className={`bar-fill${job.percent === null ? " bar-unknown" : ""}`} style={job.percent === null ? undefined : { width: `${Math.max(2, Math.min(100, job.percent))}%` }} />
          </div>
          {job.phases && job.phases.length > 1 && (
            <p className="job-phase">
              Step {(job.phase ?? 0) + 1} of {job.phases.length}: {job.phases[job.phase ?? 0]}
            </p>
          )}
          <p className="job-message">{[job.stage, job.message].filter(Boolean).join(" · ") || "Starting"}</p>
          {memoryShare > 0.5 && (
            <p className={`job-memory${memoryShare > 0.85 ? " is-high" : ""}`}>
              Using {formatBytes(job.memoryBytes)} of the {formatBytes(job.ceilingBytes)} it may use.
            </p>
          )}
        </>
      )}
      {job.state === "done" && <p className="job-message">{job.message || "Done"}</p>}
      {job.state === "cancelled" && <p className="job-message">Cancelled</p>}
      {job.state === "failed" && job.problem && (
        <div className="problem" role="alert">
          <p className="problem-title">{job.problem.title}</p>
          {job.problem.remedies.length > 0 && (
            <ul className="remedies">
              {job.problem.remedies.map((remedy) => (
                <li key={remedy}>{remedy}</li>
              ))}
            </ul>
          )}
          {job.problem.detail && (
            <details>
              <summary>Detail</summary>
              <pre className="code-block">{job.problem.detail}</pre>
            </details>
          )}
        </div>
      )}
    </li>
  );
}
