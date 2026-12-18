package agentruntime

import (
	"bufio"
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
)

// Runner dispatches to the configured agent runtime engine.
type Runner struct {
	Engine     string
	NodePath   string
	WorkerPath string
	RustBinary string
}

func (r Runner) Run(ctx context.Context, req Request, execute ToolExecutor, emit func(Event), bind func(Control) func()) (*Result, error) {
	switch strings.ToLower(strings.TrimSpace(r.Engine)) {
	case "", "pi":
		return (Pi{NodePath: r.NodePath, WorkerPath: r.WorkerPath}).Run(ctx, req, execute, emit, bind)
	case "rust":
		return (Rust{BinaryPath: r.RustBinary}).Run(ctx, req, execute, emit, bind)
	default:
		return nil, fmt.Errorf("unsupported agent runtime %q", r.Engine)
	}
}

// Rust runs the agent loop in the Rust agent-host binary. Tool execution stays
// in the Go host and crosses the process boundary as JSONL records.
type Rust struct {
	BinaryPath string
}

func rustBinaryName() string {
	if runtime.GOOS == "windows" {
		return "agent-host.exe"
	}
	return "agent-host"
}

// ResolveRustBinary finds an explicit binary, a packaged runtime, or a local
// Cargo build output.
func ResolveRustBinary(configured string) (string, error) {
	if strings.TrimSpace(configured) != "" {
		path, err := filepath.Abs(configured)
		if err != nil {
			return "", err
		}
		if st, err := os.Stat(path); err != nil || !st.Mode().IsRegular() {
			return "", fmt.Errorf("Rust agent runtime binary does not exist: %s", path)
		}
		return path, nil
	}
	for _, candidate := range rustBinaryCandidates() {
		if st, err := os.Stat(candidate); err == nil && st.Mode().IsRegular() {
			return candidate, nil
		}
	}
	return "", errors.New("Rust agent runtime binary missing; build with `cd rust && cargo build --release`, or configure agent_runtime.rust_binary")
}

func rustBinaryCandidates() []string {
	name := rustBinaryName()
	var candidates []string
	if exe, err := os.Executable(); err == nil {
		candidates = append(candidates, filepath.Join(filepath.Dir(exe), "runtime", "rust", name))
	}
	cwd, err := os.Getwd()
	if err != nil {
		return candidates
	}
	for dir := cwd; ; dir = filepath.Dir(dir) {
		for _, profile := range []string{"release", "debug"} {
			candidates = append(candidates, filepath.Join(dir, "rust", "target", profile, name))
		}
		if _, err := os.Stat(filepath.Join(dir, "go.mod")); err == nil {
			break
		}
		if dir == filepath.Dir(dir) {
			break
		}
	}
	return candidates
}

// EnsureRustRuntime verifies the Rust binary before the server accepts tasks.
func EnsureRustRuntime(configured string) error {
	_, err := ResolveRustBinary(configured)
	return err
}

type rustContentPart struct {
	Type     string `json:"type"`
	Text     string `json:"text,omitempty"`
	MimeType string `json:"mime_type,omitempty"`
	Data     string `json:"data,omitempty"`
}

type rustToolCall struct {
	ID             string         `json:"id"`
	ProviderID     string         `json:"provider_id,omitempty"`
	SessionEntryID string         `json:"session_entry_id,omitempty"`
	Name           string         `json:"name"`
	Arguments      map[string]any `json:"arguments"`
}

type rustMessage struct {
	Role       string            `json:"role"`
	Content    []rustContentPart `json:"content,omitempty"`
	ToolCalls  []rustToolCall    `json:"tool_calls,omitempty"`
	ToolCallID string            `json:"tool_call_id,omitempty"`
	Name       string            `json:"name,omitempty"`
	IsError    *bool             `json:"is_error,omitempty"`
}

type rustModelSpec struct {
	Provider      string            `json:"provider"`
	Model         string            `json:"model"`
	BaseURL       string            `json:"base_url,omitempty"`
	APIKey        string            `json:"api_key,omitempty"`
	ContextWindow int               `json:"context_window,omitempty"`
	MaxTokens     int               `json:"max_tokens,omitempty"`
	Temperature   *float64          `json:"temperature,omitempty"`
	Reasoning     *bool             `json:"reasoning,omitempty"`
	Headers       map[string]string `json:"headers,omitempty"`
	ChannelID     string            `json:"channel_id,omitempty"`
	ChannelName   string            `json:"channel_name,omitempty"`
	ImageInput    *bool             `json:"image_input,omitempty"`
	Extra         map[string]any    `json:"extra,omitempty"`
}

type rustToolSpec struct {
	Name         string         `json:"name"`
	Description  string         `json:"description"`
	Parameters   map[string]any `json:"parameters"`
	OutputSchema map[string]any `json:"output_schema,omitempty"`
}

type rustRunRequest struct {
	RunID              string          `json:"run_id"`
	ConversationID     string          `json:"conversation_id"`
	SystemPrompt       string          `json:"system_prompt"`
	History            []rustMessage   `json:"history"`
	UserMessage        rustMessage     `json:"user_message"`
	Model              rustModelSpec   `json:"model"`
	Tools              []rustToolSpec  `json:"tools"`
	ToolSearch         bool            `json:"tool_search"`
	ToolSearchMinTools int             `json:"tool_search_min_tools,omitempty"`
	AlwaysVisibleTools []string        `json:"always_visible_tools,omitempty"`
	Codemode           bool            `json:"codemode"`
	GenerateOnly       bool            `json:"generate_only,omitempty"`
	SessionDir         string          `json:"session_dir,omitempty"`
	NativeWorkflow     *NativeWorkflow `json:"native_workflow,omitempty"`
	FallbackModels     []rustModelSpec `json:"fallback_models,omitempty"`
	RetryMax           int             `json:"retry_max,omitempty"`
	RetryMaxDelayMS    int             `json:"retry_max_delay_ms,omitempty"`
	MaxTurns           int             `json:"max_turns"`
}

type rustUsage struct {
	InputTokens      int `json:"input_tokens"`
	OutputTokens     int `json:"output_tokens"`
	CacheReadTokens  int `json:"cache_read_tokens"`
	CacheWriteTokens int `json:"cache_write_tokens"`
}

type rustRecord struct {
	Type           string          `json:"type"`
	RunID          string          `json:"run_id,omitempty"`
	ExecutionID    string          `json:"execution_id,omitempty"`
	Call           json.RawMessage `json:"call,omitempty"`
	SessionEntryID string          `json:"session_entry_id,omitempty"`
	ProviderID     string          `json:"provider_id,omitempty"`
	Event          json.RawMessage `json:"event,omitempty"`
	Message        string          `json:"message,omitempty"`
}

type rustEvent struct {
	Type            string          `json:"type"`
	Turn            int             `json:"turn,omitempty"`
	Text            string          `json:"text,omitempty"`
	Response        string          `json:"response,omitempty"`
	Error           string          `json:"error,omitempty"`
	StopReason      json.RawMessage `json:"stop_reason,omitempty"`
	History         []rustMessage   `json:"history,omitempty"`
	Usage           rustUsage       `json:"usage,omitempty"`
	Attempt         int             `json:"attempt,omitempty"`
	MaxAttempts     int             `json:"max_attempts,omitempty"`
	DelayMS         int64           `json:"delay_ms,omitempty"`
	MaxTurns        int             `json:"max_turns,omitempty"`
	FromModel       string          `json:"from_model,omitempty"`
	ToModel         string          `json:"to_model,omitempty"`
	FromIndex       int             `json:"from_index,omitempty"`
	ToIndex         int             `json:"to_index,omitempty"`
	FromChannelID   string          `json:"from_channel_id,omitempty"`
	FromChannelName string          `json:"from_channel_name,omitempty"`
	ToChannelID     string          `json:"to_channel_id,omitempty"`
	ToChannelName   string          `json:"to_channel_name,omitempty"`
	Reason          string          `json:"reason,omitempty"`
}

type rustToolResult struct {
	Content     string      `json:"content"`
	Images      []rustImage `json:"images,omitempty"`
	IsError     bool        `json:"is_error"`
	ExecutionID string      `json:"execution_id,omitempty"`
	Structured  any         `json:"structured,omitempty"`
	Terminate   bool        `json:"terminate,omitempty"`
}

type rustImage struct {
	MimeType string `json:"mime_type"`
	Data     string `json:"data"`
}

func (r Rust) Run(ctx context.Context, req Request, execute ToolExecutor, emit func(Event), bind func(Control) func()) (*Result, error) {
	binary, err := ResolveRustBinary(r.BinaryPath)
	if err != nil {
		return nil, err
	}
	if strings.TrimSpace(req.RunID) == "" {
		return nil, errors.New("rust runtime requires a run ID")
	}
	conversationID := strings.TrimSpace(req.ConversationID)
	if conversationID == "" {
		conversationID = req.RunID
	}
	releaseSession, err := acquireSession(ctx, req.SessionDir)
	if err != nil {
		return nil, err
	}
	defer releaseSession()
	systemPrompt := req.SystemPrompt + req.SystemPromptDynamic
	runCtx, cancelRun := context.WithCancel(ctx)
	defer cancelRun()

	history, err := rustHistoryFromJSON(req.History)
	if err != nil {
		return nil, err
	}
	userParts := make([]rustContentPart, 0, 1+len(req.Images))
	if req.Message != "" {
		userParts = append(userParts, rustContentPart{Type: "text", Text: req.Message})
	}
	for _, image := range req.Images {
		userParts = append(userParts, rustContentPart{
			Type:     "image",
			MimeType: image.MIMEType,
			Data:     base64.StdEncoding.EncodeToString(image.Data),
		})
	}
	tools := make([]rustToolSpec, 0, len(req.Tools))
	for _, tool := range req.Tools {
		parameters := tool.Parameters
		if parameters == nil {
			parameters = map[string]any{"type": "object", "properties": map[string]any{}}
		}
		tools = append(tools, rustToolSpec{
			Name:         tool.Name,
			Description:  tool.Description,
			Parameters:   parameters,
			OutputSchema: tool.OutputSchema,
		})
	}
	model, providerKind := rustModelFromRequest(req.Model)
	fallbackModels := make([]rustModelSpec, 0, len(req.FallbackModels))
	for _, fallback := range req.FallbackModels {
		spec, _ := rustModelFromRequest(fallback)
		fallbackModels = append(fallbackModels, spec)
	}
	maxTurns := req.MaxTurns
	if maxTurns <= 0 {
		maxTurns = 32
	}
	wireRequest := rustRunRequest{
		RunID:              req.RunID,
		ConversationID:     conversationID,
		SystemPrompt:       systemPrompt,
		History:            history,
		UserMessage:        rustMessage{Role: "user", Content: userParts},
		Model:              model,
		Tools:              tools,
		ToolSearch:         req.ToolSearch,
		ToolSearchMinTools: req.ToolSearchMinTools,
		AlwaysVisibleTools: req.AlwaysVisibleTools,
		Codemode:           req.Codemode,
		GenerateOnly:       req.GenerateOnly,
		SessionDir:         req.SessionDir,
		NativeWorkflow:     req.NativeWorkflow,
		FallbackModels:     fallbackModels,
		RetryMax:           req.RetryMax,
		RetryMaxDelayMS:    req.RetryMaxDelayMS,
		MaxTurns:           maxTurns,
	}

	cmd := exec.CommandContext(ctx, binary, "--stdio-bridge")
	cmd.Env = rustHostEnv()
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return nil, err
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Start(); err != nil {
		return nil, fmt.Errorf("start Rust agent runtime: %w", err)
	}
	waited := false
	waitProcess := func() error {
		if waited {
			return nil
		}
		waited = true
		_ = stdin.Close()
		return cmd.Wait()
	}
	defer func() {
		if !waited {
			_ = cmd.Process.Kill()
			_ = waitProcess()
		}
	}()

	var writeMu sync.Mutex
	writeRecord := func(record any) error {
		data, err := json.Marshal(record)
		if err != nil {
			return err
		}
		data = append(data, '\n')
		writeMu.Lock()
		defer writeMu.Unlock()
		_, err = stdin.Write(data)
		return err
	}
	if err := writeRecord(map[string]any{"type": "run", "request": wireRequest}); err != nil {
		return nil, fmt.Errorf("send run request to Rust runtime: %w", err)
	}

	if bind != nil {
		unbind := bind(Control{
			Steer: func(note string) error {
				return writeRecord(map[string]any{
					"type": "control", "run_id": req.RunID, "action": "steer", "text": note,
				})
			},
			Cancel: func() error {
				cancelRun()
				return writeRecord(map[string]any{
					"type": "control", "run_id": req.RunID, "action": "cancel",
				})
			},
		})
		if unbind != nil {
			defer unbind()
		}
	}

	var (
		result    *Result
		runErr    error
		pending   sync.WaitGroup
		terminal  bool
		turnUsage rustUsage
	)
	scanner := bufio.NewScanner(stdout)
	scanner.Buffer(make([]byte, 4096), maxRecordBytes)
	for scanner.Scan() {
		var record rustRecord
		if err := json.Unmarshal(scanner.Bytes(), &record); err != nil {
			runErr = fmt.Errorf("invalid Rust runtime record: %w", err)
			continue
		}
		switch record.Type {
		case "tool_call":
			var wireCall rustToolCall
			if len(record.Call) == 0 || json.Unmarshal(record.Call, &wireCall) != nil {
				_ = writeRecord(map[string]any{
					"type":         "tool_result",
					"execution_id": record.ExecutionID,
					"result": rustToolResult{
						Content: "invalid tool call payload from Rust runtime",
						IsError: true,
					},
				})
				continue
			}
			providerID := firstNonEmpty(record.ProviderID, wireCall.ProviderID, wireCall.ID)
			sessionEntryID := firstNonEmpty(record.SessionEntryID, wireCall.SessionEntryID, wireCall.ID)
			call := ToolCall{
				ID:             wireCall.ID,
				ProviderID:     providerID,
				SessionEntryID: sessionEntryID,
				Name:           wireCall.Name,
				Arguments:      wireCall.Arguments,
			}
			executionID := record.ExecutionID
			pending.Add(1)
			go func() {
				defer pending.Done()
				reply := ToolResult{Content: "tool bridge unavailable", IsError: true}
				func() {
					defer func() {
						if recovered := recover(); recovered != nil {
							reply = ToolResult{Content: fmt.Sprintf("tool executor panicked: %v", recovered), IsError: true}
						}
					}()
					if execute != nil {
						res, err := execute(runCtx, call)
						reply = res
						if err != nil {
							if strings.TrimSpace(reply.Content) == "" {
								reply.Content = err.Error()
							}
							reply.IsError = true
						}
					} else {
						reply.Content = "tool not executable: " + call.Name
					}
				}()
				_ = writeRecord(map[string]any{
					"type":         "tool_result",
					"execution_id": executionID,
					"result": rustToolResult{
						Content:     reply.Content,
						Images:      rustImagesFromGo(reply.Images),
						IsError:     reply.IsError,
						ExecutionID: reply.ExecutionID,
						Structured:  reply.StructuredContent,
						Terminate:   reply.Terminate,
					},
				})
			}()
		case "event":
			var event rustEvent
			if err := json.Unmarshal(record.Event, &event); err != nil {
				continue
			}
			switch event.Type {
			case "turn_started":
				if emit != nil {
					emit(Event{Type: "turn_start"})
				}
			case "text_delta":
				if emit != nil {
					emit(piStreamEvent("text_delta", event.Text))
				}
			case "thinking_delta":
				if emit != nil {
					emit(piStreamEvent("thinking_delta", event.Text))
				}
			case "model_retry":
				if emit != nil {
					data, _ := json.Marshal(map[string]any{
						"attempt":      event.Attempt,
						"maxAttempts":  event.MaxAttempts,
						"delayMs":      event.DelayMS,
						"errorMessage": event.Error,
					})
					emit(Event{Type: "auto_retry_start", Data: data})
				}
			case "model_failover":
				if emit != nil {
					data, _ := json.Marshal(map[string]any{
						"model":           event.ToModel,
						"channel":         event.ToIndex,
						"channelId":       event.ToChannelID,
						"channelName":     event.ToChannelName,
						"fromModel":       event.FromModel,
						"fromChannelId":   event.FromChannelID,
						"fromChannelName": event.FromChannelName,
						"reason":          event.Reason,
					})
					emit(Event{Type: "model_failover", Data: data})
				}
			case "segment_wrapup_start":
				if emit != nil {
					data, _ := json.Marshal(map[string]any{"maxTurns": event.MaxTurns})
					emit(Event{Type: "segment_wrapup_start", Data: data})
				}
			case "usage":
				turnUsage.InputTokens += event.Usage.InputTokens
				turnUsage.OutputTokens += event.Usage.OutputTokens
				turnUsage.CacheReadTokens += event.Usage.CacheReadTokens
				turnUsage.CacheWriteTokens += event.Usage.CacheWriteTokens
			case "turn_finished":
				if emit != nil {
					emit(piUsageEvent(turnUsage, providerKind))
				}
				turnUsage = rustUsage{}
			case "run_finished":
				status := rustStatus(event.StopReason)
				historyJSON, _ := rustHistoryToJSON(event.History, req.GenerateOnly)
				result = &Result{
					Response:    event.Response,
					History:     historyJSON,
					Status:      status,
					TotalTokens: event.Usage.InputTokens + event.Usage.OutputTokens,
				}
				if status == "failed" && event.Error != "" {
					runErr = errors.New(event.Error)
				}
				terminal = true
			case "run_failed":
				runErr = errors.New(event.Error)
				terminal = true
			}
		case "error":
			if !terminal {
				runErr = errors.New(record.Message)
			}
		}
		if terminal {
			break
		}
	}
	cancelRun()
	pending.Wait()
	waitErr := waitProcess()
	if !terminal {
		detail := strings.TrimSpace(stderr.String())
		if ctxErr := ctx.Err(); ctxErr != nil {
			return nil, ctxErr
		}
		if runErr != nil {
			return nil, runErr
		}
		if waitErr != nil {
			if detail != "" {
				return nil, fmt.Errorf("Rust agent runtime exited: %w: %s", waitErr, detail)
			}
			return nil, fmt.Errorf("Rust agent runtime exited: %w", waitErr)
		}
		return nil, errors.New("Rust agent runtime ended without a run result")
	}
	if result != nil && result.Status == "canceled" {
		return result, nil
	}
	return result, runErr
}

func rustHostEnv() []string {
	env := make([]string, 0, len(os.Environ())+1)
	for _, item := range os.Environ() {
		key, _, _ := strings.Cut(item, "=")
		switch key {
		case "AGENT_PROVIDER", "AGENT_SESSION_DIR", "AGENT_HOST_TOKEN":
			continue
		}
		env = append(env, item)
	}
	env = append(env, "AGENT_PROVIDER=auto")
	return env
}

func rustModelFromRequest(model Model) (rustModelSpec, string) {
	provider := strings.ToLower(strings.TrimSpace(model.Provider))
	api := strings.ToLower(strings.TrimSpace(model.API))
	compatThinking := ""
	if model.Compat != nil {
		compatThinking, _ = model.Compat["thinkingFormat"].(string)
	}
	kind := "openai"
	switch {
	case provider == "echo":
		kind = "echo"
	case provider == "claude" || provider == "anthropic" || strings.HasPrefix(api, "anthropic"):
		kind = "anthropic"
	case provider == "deepseek" || strings.EqualFold(compatThinking, "deepseek"):
		kind = "deepseek"
	}
	spec := rustModelSpec{
		Provider:      kind,
		Model:         model.ID,
		BaseURL:       strings.TrimSpace(model.BaseURL),
		APIKey:        model.APIKey,
		ContextWindow: model.ContextWindow,
		MaxTokens:     model.MaxTokens,
		Temperature:   model.Temperature,
		Headers:       model.Headers,
		ChannelID:     model.ChannelID,
		ChannelName:   model.ChannelName,
		ImageInput:    model.ImageInput,
		Extra:         model.ExtraFields,
	}
	if kind == "deepseek" {
		spec.Reasoning = model.Reasoning
	}
	return spec, kind
}

type rustHistoryToolCall struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Function struct {
		Name      string `json:"name"`
		Arguments string `json:"arguments"`
	} `json:"function"`
}

type rustHistoryMessage struct {
	Role             string                `json:"role"`
	Content          string                `json:"content"`
	ReasoningContent string                `json:"reasoning_content"`
	ToolCalls        []rustHistoryToolCall `json:"tool_calls"`
	ToolCallID       string                `json:"tool_call_id"`
	ToolName         string                `json:"tool_name"`
}

func rustHistoryFromJSON(raw json.RawMessage) ([]rustMessage, error) {
	if len(bytes.TrimSpace(raw)) == 0 {
		return []rustMessage{}, nil
	}
	var messages []rustHistoryMessage
	if err := json.Unmarshal(raw, &messages); err != nil {
		return nil, fmt.Errorf("decode history for Rust runtime: %w", err)
	}
	out := make([]rustMessage, 0, len(messages))
	for _, message := range messages {
		role := strings.ToLower(strings.TrimSpace(message.Role))
		converted := rustMessage{Role: role}
		if message.Content != "" {
			converted.Content = append(converted.Content, rustContentPart{Type: "text", Text: message.Content})
		}
		switch role {
		case "assistant":
			if message.ReasoningContent != "" {
				converted.Content = append([]rustContentPart{{Type: "thinking", Text: message.ReasoningContent}}, converted.Content...)
			}
			for _, call := range message.ToolCalls {
				arguments := map[string]any{}
				if strings.TrimSpace(call.Function.Arguments) != "" {
					_ = json.Unmarshal([]byte(call.Function.Arguments), &arguments)
				}
				converted.ToolCalls = append(converted.ToolCalls, rustToolCall{
					ID: call.ID, Name: call.Function.Name, Arguments: arguments,
				})
			}
		case "tool":
			converted.ToolCallID = message.ToolCallID
			if message.ToolName != "" {
				converted.Name = message.ToolName
			}
		}
		out = append(out, converted)
	}
	return out, nil
}

type traceToolCall struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Function struct {
		Name      string `json:"name"`
		Arguments string `json:"arguments"`
	} `json:"function"`
}

type traceMessage struct {
	Role             string          `json:"role"`
	Content          string          `json:"content,omitempty"`
	ReasoningContent string          `json:"reasoning_content,omitempty"`
	ToolCalls        []traceToolCall `json:"tool_calls,omitempty"`
	ToolCallID       string          `json:"tool_call_id,omitempty"`
	ToolName         string          `json:"tool_name,omitempty"`
}

func rustHistoryToJSON(messages []rustMessage, generateOnly bool) (json.RawMessage, error) {
	out := make([]traceMessage, 0, len(messages))
	for _, message := range messages {
		var text, thinking strings.Builder
		for _, part := range message.Content {
			switch part.Type {
			case "text":
				text.WriteString(part.Text)
			case "thinking":
				thinking.WriteString(part.Text)
			}
		}
		converted := traceMessage{
			Role:             message.Role,
			Content:          text.String(),
			ReasoningContent: thinking.String(),
			ToolCallID:       message.ToolCallID,
			ToolName:         message.Name,
		}
		for _, call := range message.ToolCalls {
			arguments, _ := json.Marshal(call.Arguments)
			var trace traceToolCall
			trace.ID = call.ID
			trace.Type = "function"
			trace.Function.Name = call.Name
			trace.Function.Arguments = string(arguments)
			converted.ToolCalls = append(converted.ToolCalls, trace)
		}
		out = append(out, converted)
	}
	if generateOnly {
		for i := len(out) - 1; i >= 0; i-- {
			if out[i].Role == "assistant" {
				out = out[i : i+1]
				break
			}
		}
	}
	data, err := json.Marshal(out)
	if err != nil {
		return nil, err
	}
	return data, nil
}

func piStreamEvent(kind, delta string) Event {
	data, _ := json.Marshal(map[string]any{
		"assistantMessageEvent": map[string]any{"type": kind, "delta": delta},
	})
	return Event{Type: "message_update", Data: data}
}

func piUsageEvent(usage rustUsage, provider string) Event {
	input := usage.InputTokens
	if provider == "openai" || provider == "deepseek" {
		input -= usage.CacheReadTokens + usage.CacheWriteTokens
		if input < 0 {
			input = 0
		}
	}
	data, _ := json.Marshal(map[string]any{
		"message": map[string]any{
			"usage": map[string]any{
				"input":      input,
				"output":     usage.OutputTokens,
				"cacheRead":  usage.CacheReadTokens,
				"cacheWrite": usage.CacheWriteTokens,
				"reasoning":  0,
			},
		},
	})
	return Event{Type: "turn_end", Data: data}
}

func rustStatus(raw json.RawMessage) string {
	stop := ""
	if len(raw) > 0 {
		if err := json.Unmarshal(raw, &stop); err != nil {
			var object map[string]string
			if json.Unmarshal(raw, &object) == nil {
				for key, value := range object {
					stop = key + ":" + value
				}
			}
		}
	}
	switch stop {
	case "end_turn", "tool_calls":
		return "completed"
	case "max_tokens", "stop_sequence":
		return "output_truncated"
	case "max_turns":
		return "iteration_limit"
	case "yielded":
		return "yielded"
	case "incomplete":
		return "incomplete"
	case "cancelled":
		return "canceled"
	default:
		return "failed"
	}
}

func firstNonEmpty(values ...string) string {
	for _, value := range values {
		if strings.TrimSpace(value) != "" {
			return value
		}
	}
	return ""
}

func rustImagesFromGo(images []Image) []rustImage {
	if len(images) == 0 {
		return nil
	}
	out := make([]rustImage, 0, len(images))
	for _, image := range images {
		out = append(out, rustImage{
			MimeType: image.MIMEType,
			Data:     base64.StdEncoding.EncodeToString(image.Data),
		})
	}
	return out
}
