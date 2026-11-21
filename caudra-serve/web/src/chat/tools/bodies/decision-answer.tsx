import type { CSSProperties } from "react"

import {
  ANSWER_LEADS,
  confidenceWords,
  KIND_TAGS,
  keptWords,
  modelWords,
  notKeptWords,
  optionLabel,
  percent,
  RELEVANT_AT,
  runnerUpWords,
  scaleOf,
  thresholdWords,
  topWords,
  type DecisionAnswer,
  type Verdict,
} from "@/chat/tools/decision-answers"

/** A probability as a thin bar, bright for what won or was kept. */
export function Meter({ value, bright }: { value: number; bright: boolean }) {
  return <span className="decision-meter" data-bright={bright || undefined} style={{ "--value": value } as CSSProperties} aria-hidden />
}

function Lead({ label, text }: { label: string; text: string }) {
  return <p className="decision-answer-lead"><span>{label}</span> {text}</p>
}

function VerdictView({ verdict }: { verdict: Verdict }) {
  const { name, kind, instructions, options, winner, runnerUp, confidence } = verdict
  const scale = scaleOf(verdict)
  return (
    <section className="decision-verdict" data-uncertain={runnerUp ? true : undefined}>
      <header>
        <strong>{name}</strong>
        <span className="decision-tag">{KIND_TAGS[kind]}</span>
        {winner && <span className="decision-winner">{optionLabel(verdict, winner)} {percent(winner.probability)}</span>}
      </header>
      {instructions && <p className="decision-muted">{instructions}</p>}
      {runnerUp && <p className="decision-warning">{runnerUpWords(verdict)}</p>}
      {scale && (
        <p className="decision-scale-row">
          <span className="decision-muted">{scale.words}</span>
          <span className="decision-scale" style={{ "--value": scale.fill } as CSSProperties} aria-hidden />
        </p>
      )}
      <ul className="decision-options">
        {options.map((option, index) => (
          <li key={index} data-won={option.won || undefined}>
            <span className="decision-option-label">{optionLabel(verdict, option)}</span>
            <Meter value={option.probability} bright={option.won} />
            <span className="decision-percent">{percent(option.probability)}</span>
            {option.description && <span className="decision-option-description">{option.description}</span>}
          </li>
        ))}
      </ul>
      {confidence !== null && <p className="decision-muted">{confidenceWords(confidence)}</p>}
    </section>
  )
}

/** A snippet's `decide()` or `rerank()` answer: each verdict with a bar per
 * option, or the candidates the rerank kept, best first. */
export function DecisionAnswerBody({ answer }: { answer: DecisionAnswer }) {
  if (answer.helper === "decide") {
    return (
      <div className="decision-answer" data-helper="decide">
        {answer.judged && <Lead label={ANSWER_LEADS.judged} text={answer.judged} />}
        {answer.verdicts.map((verdict, index) => <VerdictView key={index} verdict={verdict} />)}
        {answer.model && <p className="decision-muted">{modelWords(answer.model)}</p>}
      </div>
    )
  }
  const { query, total, kept, threshold, topK } = answer
  const dropped = total - kept.length
  return (
    <div className="decision-answer" data-helper="rerank">
      {query && <Lead label={ANSWER_LEADS.query} text={query} />}
      <p>
        {keptWords(kept.length, total)}
        {threshold !== null && <span className="decision-muted"> · {thresholdWords(threshold)}</span>}
        {topK !== null && <span className="decision-muted"> · {topWords(topK)}</span>}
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
      {dropped > 0 && <p className="decision-muted">{notKeptWords(dropped)}</p>}
    </div>
  )
}
