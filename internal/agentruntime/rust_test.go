package agentruntime

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
)

func TestRustModelFromRequestRoutesProviders(t *testing.T) {
	cases := []struct {
		name     string
		model    Model
		wantKind string
		wantReas bool
	}{
		{
			name:     "deepseek keeps reasoning",
			model:    Model{Provider: "deepseek", ID: "deepseek-chat", Reasoning: boolPtr(true)},
			wantKind: "deepseek",
			wantReas: true,
		},
		{
			name:     "openai compatibility with deepseek thinking format",
			model:    Model{Provider: "openai", ID: "deepseek-reasoner", Compat: map[string]any{"thinkingFormat": "deepseek"}},
			wantKind: "deepseek",
		},
		{
			name:     "anthropic via api",
			model:    Model{Provider: "custom", API: "anthropic-messages", ID: "claude-sonnet"},
			wantKind: "anthropic",
		},
		{
			name:     "openai compatible gateway",
			model:    Model{Provider: "openrouter", ID: "gpt-4.1", Reasoning: boolPtr(true)},
			wantKind: "openai",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			spec, kind := rustModelFromRequest(tc.model)
			if kind != tc.wantKind || spec.Provider != tc.wantKind {
				t.Fatalf("kind = %q / %q, want %q", kind, spec.Provider, tc.wantKind)
			}
			if (spec.Reasoning != nil) != tc.wantReas {
				t.Fatalf("reasoning = %v, want set=%v", spec.Reasoning, tc.wantReas)
			}
		})
	}
}

func TestRustHistoryRoundTrip(t *testing.T) {
	raw := json.RawMessage(`[
		{"role":"user","content":"hi"},
		{"role":"assistant","content":"checking","reasoning_content":"think","tool_calls":[{"id":"call-1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"x\"}"}}]},
		{"role":"tool","content":"ok","tool_call_id":"call-1","tool_name":"echo"}
	]`)
	history, err := rustHistoryFromJSON(raw)
	if err != nil {
		t.Fatalf("convert history: %v", err)
	}
	if len(history) != 3 {
		t.Fatalf("history len = %d", len(history))
	}
	if got := history[1].Content; len(got) != 2 || got[0].Type != "thinking" || got[1].Type != "text" {
		t.Fatalf("assistant content = %+v", got)
	}
	if got := history[1].ToolCalls[0]; got.ID != "call-1" || got.Name != "echo" || got.Arguments["text"] != "x" {
		t.Fatalf("tool call = %+v", got)
	}
	if history[2].ToolCallID != "call-1" || history[2].Name != "echo" {
		t.Fatalf("tool message = %+v", history[2])
	}
	back, err := rustHistoryToJSON(history, false)
	if err != nil {
		t.Fatalf("convert back: %v", err)
	}
	var messages []traceMessage
	if err := json.Unmarshal(back, &messages); err != nil {
		t.Fatalf("decode back: %v", err)
	}
	if messages[1].ReasoningContent != "think" || messages[1].ToolCalls[0].Function.Arguments != `{"text":"x"}` {
		t.Fatalf("round trip = %+v", messages[1])
	}
}

func TestRustHistoryGenerateOnlyKeepsLastAssistant(t *testing.T) {
	history := []rustMessage{
		{Role: "user", Content: []rustContentPart{{Type: "text", Text: "hi"}}},
		{Role: "assistant", Content: []rustContentPart{{Type: "text", Text: "proposal"}}},
	}
	raw, err := rustHistoryToJSON(history, true)
	if err != nil {
		t.Fatalf("convert: %v", err)
	}
	var messages []traceMessage
	if err := json.Unmarshal(raw, &messages); err != nil {
		t.Fatalf("decode: %v", err)
	}
	if len(messages) != 1 || messages[0].Content != "proposal" {
		t.Fatalf("generateOnly history = %+v", messages)
	}
}

func TestRustStatusMapping(t *testing.T) {
	cases := map[string]string{
		`"end_turn"`:    "completed",
		`"tool_calls"`:  "completed",
		`"max_tokens"`:  "output_truncated",
		`"max_turns"`:   "iteration_limit",
		`"cancelled"`:   "canceled",
		`{"other":"x"}`: "failed",
	}
	for raw, want := range cases {
		if got := rustStatus(json.RawMessage(raw)); got != want {
			t.Fatalf("status(%s) = %q, want %q", raw, got, want)
		}
	}
}

func TestRustRunnerDelegatesToolCallsToHost(t *testing.T) {
	dir := t.TempDir()
	source := filepath.Join(dir, "main.go")
	if err := os.WriteFile(source, []byte(fakeRustHostSource), 0o600); err != nil {
		t.Fatalf("write helper source: %v", err)
	}
	helper := filepath.Join(dir, "fake-agent-host")
	if runtime.GOOS == "windows" {
		helper += ".exe"
	}
	build := exec.Command("go", "build", "-o", helper, source)
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build helper: %v\n%s", err, output)
	}

	var events []Event
	executions := 0
	execute := func(_ context.Context, call ToolCall) (ToolResult, error) {
		executions++
		if call.Name != "echo" || call.Arguments["text"] != "hi" {
			t.Fatalf("unexpected tool call: %+v", call)
		}
		return ToolResult{Content: "echo: hi", ExecutionID: "exec-1"}, nil
	}
	result, err := (Rust{BinaryPath: helper}).Run(
		context.Background(),
		Request{RunID: "run-1", ConversationID: "conv-1", Message: "call echo", Model: Model{Provider: "openai", ID: "test"}, MaxTurns: 3},
		execute,
		func(event Event) { events = append(events, event) },
		nil,
	)
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if executions != 1 {
		t.Fatalf("executions = %d, want 1", executions)
	}
	if result.Response != "echo: hi" || result.Status != "completed" {
		t.Fatalf("result = %+v", result)
	}
	var sawText bool
	for _, event := range events {
		if event.Type == "message_update" && strings.Contains(string(event.Data), "hello") {
			sawText = true
		}
	}
	if !sawText {
		t.Fatalf("missing text delta event: %+v", events)
	}
}

func TestRustRunnerEchoWithRealBinary(t *testing.T) {
	binary := findRealRustBinary(t)
	result, err := (Rust{BinaryPath: binary}).Run(
		context.Background(),
		Request{RunID: "run-echo", ConversationID: "conv-echo", Message: "hello rust", Model: Model{Provider: "echo", ID: "echo"}, MaxTurns: 2},
		nil, nil, nil,
	)
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if result.Response != "hello rust" || result.Status != "completed" {
		t.Fatalf("result = %+v", result)
	}
}

func TestRustRunnerExecutesToolThroughRealBinary(t *testing.T) {
	binary := findRealRustBinary(t)
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasSuffix(r.URL.Path, "/chat/completions") {
			http.Error(w, "unexpected path "+r.URL.Path, http.StatusNotFound)
			return
		}
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		attempt := requests.Add(1)
		w.Header().Set("Content-Type", "text/event-stream")
		flusher, _ := w.(http.Flusher)
		if attempt == 1 {
			fmt.Fprint(w, "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"text\\\":\\\"hello\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n")
		} else {
			messages, _ := json.Marshal(body["messages"])
			if !strings.Contains(string(messages), "echo: hello") {
				t.Errorf("second model request is missing the tool result: %s", messages)
			}
			fmt.Fprint(w, "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"},\"finish_reason\":\"stop\"}]}\n\n")
		}
		fmt.Fprint(w, "data: [DONE]\n\n")
		flusher.Flush()
	}))
	defer server.Close()

	executions := 0
	result, err := (Rust{BinaryPath: binary}).Run(
		context.Background(),
		Request{
			RunID: "run-e2e", ConversationID: "conv-e2e", Message: "please call echo", MaxTurns: 4,
			Model: Model{Provider: "openai", API: "openai-completions", ID: "test-model", BaseURL: server.URL, APIKey: "test-key"},
			Tools: []Tool{{
				Name: "echo", Description: "Echo text",
				Parameters: map[string]any{
					"type":       "object",
					"properties": map[string]any{"text": map[string]any{"type": "string"}},
					"required":   []string{"text"},
				},
			}},
		},
		func(_ context.Context, call ToolCall) (ToolResult, error) {
			executions++
			if call.Name != "echo" || call.Arguments["text"] != "hello" {
				t.Fatalf("unexpected tool call: %+v", call)
			}
			return ToolResult{Content: "echo: hello"}, nil
		},
		nil, nil,
	)
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if executions != 1 || requests.Load() != 2 {
		t.Fatalf("executions = %d, model requests = %d", executions, requests.Load())
	}
	if result.Response != "final answer" || result.Status != "completed" {
		t.Fatalf("result = %+v", result)
	}
}

func findRealRustBinary(t *testing.T) string {
	t.Helper()
	candidates := []string{
		filepath.Join("..", "..", "rust", "target", "debug", rustBinaryName()),
		filepath.Join("..", "..", "rust", "target", "release", rustBinaryName()),
	}
	for _, candidate := range candidates {
		if st, err := os.Stat(candidate); err == nil && st.Mode().IsRegular() {
			return candidate
		}
	}
	t.Skip("Rust agent-host binary not built")
	return ""
}

func boolPtr(value bool) *bool { return &value }

const fakeRustHostSource = `package main

import (
	"bufio"
	"encoding/json"
	"os"
)

func write(value any) {
	data, _ := json.Marshal(value)
	os.Stdout.Write(append(data, '\n'))
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	scanner.Buffer(make([]byte, 4096), 4*1024*1024)
	for scanner.Scan() {
		var record map[string]any
		if json.Unmarshal(scanner.Bytes(), &record) != nil {
			continue
		}
		if record["type"] != "run" {
			continue
		}
		request, _ := record["request"].(map[string]any)
		runID, _ := request["run_id"].(string)
		write(map[string]any{"type": "event", "run_id": runID, "event": map[string]any{"type": "turn_started", "turn": 1}})
		write(map[string]any{
			"type": "tool_call", "run_id": runID, "call_id": "call-1", "execution_id": runID + ":call-1",
			"call": map[string]any{"id": "call-1", "name": "echo", "arguments": map[string]any{"text": "hi"}},
		})
		for scanner.Scan() {
			var reply map[string]any
			if json.Unmarshal(scanner.Bytes(), &reply) != nil || reply["type"] != "tool_result" {
				continue
			}
			result, _ := reply["result"].(map[string]any)
			content, _ := result["content"].(string)
			write(map[string]any{"type": "event", "run_id": runID, "event": map[string]any{"type": "text_delta", "text": "hello"}})
			write(map[string]any{"type": "event", "run_id": runID, "event": map[string]any{
				"type": "run_finished", "response": content, "stop_reason": "end_turn",
				"history": []map[string]any{{"role": "user", "content": []map[string]any{{"type": "text", "text": "call echo"}}}},
				"usage": map[string]any{"input_tokens": 1, "output_tokens": 1},
			}})
			return
		}
	}
}
`
