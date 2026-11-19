import type { CSSProperties } from "react"

import { percent, RELEVANT_AT, type DecisionAnswer, type Verdict, type VerdictOption } from "@/chat/tools/decision-answers"

const KIND_TAGS: Record<Verdict["kind"], string> = { predicate: "Predicate", choice: "Choice", score: "Score" }

/** A probability as a thin bar, bright for what won or was kept. */
export function Meter({ value, bright }: { value: number; bright: boolean }) {
  return <span className="decision-meter" data-bright={bright || undefined} style={{ "--value": value } as CSSProperties} aria-hidden />
}

function Lead({ label, text }: { label: string; text: string }) {
  return <p className="decision-answer-lead"><span>{label}</span> {text}</p>
}

function VerdictView({ verdict }: { verdict: Verdict }) {
  const { name, kind, instructions, options, winner, runnerUp, score, confidence } = verdict
  const labelOf = (option: VerdictOption) => (kind === "score" ? `${options.indexOf(option)} ${option.label}` : option.label)
  const last = Math.max(1, options.length - 1)
  return (
    <section className="decision-verdict" data-uncertain={runnerUp ? true : undefined}>
      <header>
        <strong>{name}</strong>
        <span className="decision-tag">{KIND_TAGS[kind]}</span>
        {winner && <span className="decision-winner">{labelOf(winner)} {percent(winner.probability)}</span>}
      </header>
      {instructions && <p className="decision-muted">{instructions}</p>}
      {runnerUp && <p className="decision-warning">uncertain, runner-up {labelOf(runnerUp)} {percent(runnerUp.probability)}</p>}
      {score !== null && (
        <p className="decision-scale-row">
          <span className="decision-muted">score {score.toFixed(2)} on 0–{last}</span>
          <span className="decision-scale" style={{ "--value": Math.min(1, Math.max(0, score / last)) } as CSSProperties} aria-hidden />
        </p>
      )}
      <ul className="decision-options">
        {options.map((option, index) => (
          <li key={index} data-won={option.won || undefined}>
            <span className="decision-option-label">{labelOf(option)}</span>
            <Meter value={option.probability} bright={option.won} />
            <span className="decision-percent">{percent(option.probability)}</span>
            {option.description && <span className="decision-option-description">{option.description}</span>}
          </li>
        ))}
      </ul>
      {confidence !== null && <p className="decision-muted">confidence {confidence.toFixed(4)}</p>}
    </section>
  )
}

/** A snippet's `decide()` or `rerank()` answer: each verdict with a bar per
 * option, or the candidates the rerank kept, best first. */
export function DecisionAnswerBody({ answer }: { answer: DecisionAnswer }) {
  if (answer.helper === "decide") {
    return (
      <div className="decision-answer" data-helper="decide">
        {answer.judged && <Lead label="Judged" text={answer.judged} />}
        {answer.verdicts.map((verdict, index) => <VerdictView key={index} verdict={verdict} />)}
        {answer.model && <p className="decision-muted">model {answer.model}</p>}
      </div>
    )
  }
  const { query, total, kept, threshold, topK } = answer
  const dropped = total - kept.length
  return (
    <div className="decision-answer" data-helper="rerank">
      {query && <Lead label="Query" text={query} />}
      <p>
        Kept {kept.length} of {total}
        {threshold !== null && <span className="decision-muted"> · threshold {threshold.toFixed(2)}</span>}
        {topK !== null && <span className="decision-muted"> · top {topK}</span>}
      </p>
      <ol className="decision-ranked">
        {kept.map(({ label, detail, score }, index) => (
          <li key={index} data-relevant={score >= RELEVANT_AT || undefined}>
            <span className="decision-muted">{index + 1}</span>
            <Meter value={score} bright={score >= RELEVANT_AT} />
            <span className="decision-percent">{percent(score)}</span>
            <span className="decision-candidate"><strong>{label}</strong>{detail && <span className="decision-muted"> {detail}</span>}</span>
          </li>
        ))}
      </ol>
      {dropped > 0 && <p className="decision-muted">{dropped} not kept</p>}
    </div>
  )
}
