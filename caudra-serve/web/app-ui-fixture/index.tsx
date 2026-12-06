import { useState } from "react"
import {
  Alert,
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  cx,
  ErrorBoundary,
  Input,
  Row,
  Spinner,
  Stack,
  Table,
  TableBody,
  TableCell,
  TableRow,
  Text,
  ToolError,
  useTheme,
  useTool,
} from "@caudra/app-ui"

import { label } from "./label.js"

type Note = { id: number; text: string; done: boolean }

export default function App() {
  const { data, error, loading, reload } = useTool<Note[]>("list_notes", { limit: 20 })
  const theme = useTheme()
  const [text, setText] = useState("")
  const [failure, setFailure] = useState<string | null>(null)

  async function add() {
    try {
      await window.caudra.call<{ id: number }>("add_note", { text })
      setText("")
      reload()
    } catch (thrown) {
      setFailure(thrown instanceof ToolError && thrown.kind === "denied" ? "Declined" : String(thrown))
    }
  }

  const stop = window.caudra.subscribe((change) => change === "state" && reload())
  if (loading) return <Spinner label="Loading notes" />
  return (
    <ErrorBoundary fallback={(thrown) => <Alert variant="destructive" title="Failed">{thrown.message}</Alert>} onError={() => stop()}>
      <Card data-theme={window.caudra.theme}>
        <CardHeader>
          <CardTitle>{label(data?.length ?? 0)}</CardTitle>
        </CardHeader>
        <CardContent>
          <Stack gap={2}>
            {error && <Alert variant="destructive">{error.kind}: {error.message}</Alert>}
            {failure && <Text variant="muted">{failure}</Text>}
            <Table>
              <TableBody>
                {data?.map((note) => (
                  <TableRow key={note.id}>
                    <TableCell className={cx("p-2", note.done && "line-through")}>{note.text}</TableCell>
                    <TableCell>
                      <Checkbox checked={note.done} readOnly />
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            <Row gap={2} align="center" justify="between">
              <Input value={text} onChange={(event) => setText(event.target.value)} />
              <Button variant="outline" size="sm" disabled={text === ""} onClick={() => void add()}>
                Add
              </Button>
              <Badge variant="secondary">{theme}</Badge>
            </Row>
          </Stack>
        </CardContent>
      </Card>
    </ErrorBoundary>
  )
}
