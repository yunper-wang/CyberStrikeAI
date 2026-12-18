package multiagent

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"cyberstrike-ai/internal/agentruntime"
	"cyberstrike-ai/internal/config"
)

func TestActivityTimeoutContextRenewsOnProgressAndDistinguishesTimeoutKinds(t *testing.T) {
	t.Run("renews_past_initial_idle_window_then_expires_on_silence", func(t *testing.T) {
		ctx, stop := newActivityTimeoutContext(context.Background(), 120*time.Millisecond, 2*time.Second)
		defer stop()

		for i := 0; i < 4; i++ {
			time.Sleep(60 * time.Millisecond)
			if ctx.Err() != nil {
				t.Fatalf("expected active context to remain alive at tick %d, got %v", i, ctx.Err())
			}
			ctx.Touch()
		}

		select {
		case <-ctx.Done():
		case <-time.After(500 * time.Millisecond):
			t.Fatal("expected idle expiration after silence")
		}
		if !errors.Is(ctx.Err(), context.DeadlineExceeded) {
			t.Fatalf("expected DeadlineExceeded, got %v", ctx.Err())
		}
		te := ctx.TimeoutError()
		if te == nil || te.Kind != ControlTimeoutIdle || !errors.Is(te, context.DeadlineExceeded) {
			t.Fatalf("expected ControlTimeoutIdle, got %+v", te)
		}
	})

	t.Run("max_duration_fires_even_with_continuous_activity", func(t *testing.T) {
		ctx, stop := newActivityTimeoutContext(context.Background(), 200*time.Millisecond, 150*time.Millisecond)
		defer stop()

		done := make(chan struct{})
		defer close(done)
		go func() {
			tk := time.NewTicker(30 * time.Millisecond)
			defer tk.Stop()
			for {
				select {
				case <-done:
					return
				case <-tk.C:
					ctx.Touch()
				}
			}
		}()

		select {
		case <-ctx.Done():
		case <-time.After(600 * time.Millisecond):
			t.Fatal("expected max_duration ceiling to fire")
		}
		te := ctx.TimeoutError()
		if te == nil || te.Kind != ControlTimeoutMax || !errors.Is(te, context.DeadlineExceeded) {
			t.Fatalf("expected ControlTimeoutMax, got %+v", te)
		}
	})

	t.Run("parent_cancel_preserves_canceled_error", func(t *testing.T) {
		parent, cancel := context.WithCancel(context.Background())
		ctx, stop := newActivityTimeoutContext(parent, time.Second, 5*time.Second)
		defer stop()

		cancel()
		select {
		case <-ctx.Done():
		case <-time.After(300 * time.Millisecond):
			t.Fatal("expected immediate propagation of parent cancel")
		}
		if !errors.Is(ctx.Err(), context.Canceled) || ctx.TimeoutError() != nil {
			t.Fatalf("expected plain context.Canceled without timeout error, got err=%v te=%+v", ctx.Err(), ctx.TimeoutError())
		}
	})
}

func TestRunNativeControlTimeWrapupBlocksReadOnlyToolsAndCompletes(t *testing.T) {
	cfg := piTestConfig(t)

	var turn atomic.Int32
	var sawWrapupRejection atomic.Bool
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		var body struct {
			Messages []struct {
				Role    string          `json:"role"`
				Content json.RawMessage `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(req.Body).Decode(&body); err != nil {
			t.Error(err)
			w.WriteHeader(400)
			return
		}
		n := turn.Add(1)
		switch n {
		case 1:
			// Exceed the 1s SegmentSeconds boundary while actively making progress.
			time.Sleep(1150 * time.Millisecond)
			piReply(w, "assessment_intents", "call-1", map[string]any{}, "")
		case 2:
			// After segment_wrapup_start, attempt another read-only query tool; host must reject it.
			piReply(w, "assessment_memory", "call-2", map[string]any{"query": "ninebot"}, "")
		default:
			for _, m := range body.Messages {
				if m.Role == "tool" && strings.Contains(string(m.Content), "进入收尾窗口") && strings.Contains(string(m.Content), "submit_plan") {
					sawWrapupRejection.Store(true)
				}
			}
			piReply(w, "submit_plan", "call-3", map[string]any{"summary": "wrapped up cleanly"}, "")
		}
	}))
	defer server.Close()
	cfg.OpenAI.BaseURL = server.URL + "/v1"

	defs := []agentruntime.Tool{
		{
			Name:        "submit_plan",
			Description: "Submit final decision",
			Parameters:  map[string]any{"type": "object", "properties": map[string]any{"summary": map[string]any{"type": "string"}}, "required": []string{"summary"}},
			Exposure:    "direct",
		},
		{
			Name:        "assessment_intents",
			Description: "Read intents",
			Parameters:  map[string]any{"type": "object", "properties": map[string]any{}},
			Exposure:    "direct",
			Annotations: map[string]bool{"readOnlyHint": true},
		},
		{
			Name:        "assessment_memory",
			Description: "Search memory",
			Parameters:  map[string]any{"type": "object", "properties": map[string]any{"query": map[string]any{"type": "string"}}},
			Exposure:    "direct",
			Annotations: map[string]bool{"readOnlyHint": true},
		},
	}

	var submitted atomic.Bool
	var wrapupEmitted atomic.Bool
	ctx := WithControlLimits(context.Background(), ControlLimits{
		IdleTimeout:    4 * time.Second,
		MaxDuration:    20 * time.Second,
		SegmentSeconds: 1,
		WrapupTurns:    3,
		MaxTurns:       10,
	})

	res, err := RunNativeControl(ctx, cfg, "wrapup-fixture", "Use submit_plan.", agentruntime.NativeWorkflow{
		Context:        "fixture state",
		CompletionTool: "submit_plan",
	}, defs, func(_ context.Context, call agentruntime.ToolCall) (agentruntime.ToolResult, error) {
		if call.Name == "submit_plan" {
			submitted.Store(true)
			return agentruntime.ToolResult{Content: "ok", StructuredContent: call.Arguments, Terminate: true}, nil
		}
		return agentruntime.ToolResult{Content: `{"ok":true}`}, nil
	}, func(e agentruntime.Event) {
		if e.Type == "segment_wrapup_start" {
			wrapupEmitted.Store(true)
		}
	})
	if err != nil {
		t.Fatalf("RunNativeControl failed: %v (res=%+v)", err, res)
	}
	if !wrapupEmitted.Load() {
		t.Fatal("expected segment_wrapup_start event after SegmentSeconds elapsed")
	}
	if !sawWrapupRejection.Load() {
		t.Fatal("expected readOnlyHint tool during wrapup to be rejected with submit_plan guidance")
	}
	if !submitted.Load() {
		t.Fatal("expected submit_plan to complete during wrapup turns")
	}
}

func TestRunNativeControlUsesRustRuntimeAndPreservesReceiptIdentity(t *testing.T) {
	binary, err := agentruntime.ResolveRustBinary("")
	if err != nil {
		t.Skip("Rust agent-host binary not built")
	}

	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		var body struct {
			Messages []struct {
				Role    string          `json:"role"`
				Content json.RawMessage `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(req.Body).Decode(&body); err != nil {
			t.Error(err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		switch calls.Add(1) {
		case 1:
			piReply(w, "submit_plan", "provider-call-1", map[string]any{"summary": "rust path"}, "")
		default:
			var sawResult bool
			for _, message := range body.Messages {
				if message.Role == "tool" && strings.Contains(string(message.Content), "rust submitted") {
					sawResult = true
				}
			}
			if !sawResult {
				t.Errorf("second model request is missing the Rust tool result: %+v", body.Messages)
			}
			piReply(w, "", "", nil, "finished")
		}
	}))
	defer server.Close()

	cfg := &config.Config{
		AgentRuntime: config.AgentRuntimeConfig{
			Engine:     "rust",
			RustBinary: binary,
			SessionDir: t.TempDir(),
		},
		OpenAI: config.OpenAIConfig{
			Provider: "openai", APIKey: "fixture-key", Model: "fixture",
			BaseURL: server.URL + "/v1", MaxTotalTokens: 32000, MaxCompletionTokens: 1024,
		},
	}
	cfg.MultiAgent.Skills.Disable = true

	definition := []agentruntime.Tool{{
		Name:        "submit_plan",
		Description: "Submit final decision",
		Parameters: map[string]any{
			"type":       "object",
			"properties": map[string]any{"summary": map[string]any{"type": "string"}},
			"required":   []string{"summary"},
		},
		Exposure: "direct",
	}}
	var submitted atomic.Bool
	res, err := RunNativeControl(
		context.Background(),
		cfg,
		"rust-native-fixture",
		"Use submit_plan.",
		agentruntime.NativeWorkflow{Context: "fixture state", CompletionTool: "submit_plan"},
		definition,
		func(_ context.Context, call agentruntime.ToolCall) (agentruntime.ToolResult, error) {
			if call.Name != "submit_plan" {
				t.Fatalf("unexpected call: %+v", call)
			}
			if call.ProviderID != "provider-call-1" || call.SessionEntryID == "" || call.ID == "" {
				t.Fatalf("Rust call identity was not preserved: %+v", call)
			}
			submitted.Store(true)
			return agentruntime.ToolResult{Content: "rust submitted"}, nil
		},
		nil,
	)
	if err != nil {
		t.Fatalf("RunNativeControl failed: %v (res=%+v)", err, res)
	}
	if !submitted.Load() || res == nil || res.Status != "completed" {
		t.Fatalf("submitted = %v, result = %+v", submitted.Load(), res)
	}
	if calls.Load() != 2 {
		t.Fatalf("model calls = %d, want 2", calls.Load())
	}
}
