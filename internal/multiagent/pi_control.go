package multiagent

import (
	"context"
	"cyberstrike-ai/internal/agentruntime"
	"cyberstrike-ai/internal/config"
	"fmt"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	"github.com/google/uuid"
)

const (
	DefaultControlIdleTimeout    = 4 * time.Minute
	DefaultControlMaxDuration    = 20 * time.Minute
	DefaultControlSegmentSeconds = 480
	DefaultControlWrapupTurns    = 3
	DefaultControlMaxTurns       = 16
)

// ControlLimits configures activity-renewed idle detection, total wall-clock
// safety ceiling, and Pi native time/turn wrapup for a RunNativeControl session.
type ControlLimits struct {
	IdleTimeout    time.Duration
	MaxDuration    time.Duration
	SegmentSeconds int
	WrapupTurns    int
	MaxTurns       int
}

type controlLimitsKey struct{}

// WithControlLimits attaches custom ControlLimits to ctx for RunNativeControl.
func WithControlLimits(ctx context.Context, limits ControlLimits) context.Context {
	return context.WithValue(ctx, controlLimitsKey{}, limits)
}

func resolveControlLimits(ctx context.Context) ControlLimits {
	var limits ControlLimits
	if v, ok := ctx.Value(controlLimitsKey{}).(ControlLimits); ok {
		limits = v
	}
	if limits.IdleTimeout <= 0 {
		limits.IdleTimeout = DefaultControlIdleTimeout
	}
	if limits.MaxDuration <= 0 {
		limits.MaxDuration = DefaultControlMaxDuration
	}
	if limits.SegmentSeconds <= 0 {
		limits.SegmentSeconds = DefaultControlSegmentSeconds
	}
	if limits.WrapupTurns <= 0 {
		limits.WrapupTurns = DefaultControlWrapupTurns
	}
	if limits.MaxTurns <= 0 {
		limits.MaxTurns = DefaultControlMaxTurns
	}
	return limits
}

type ControlTimeoutKind string

const (
	ControlTimeoutIdle ControlTimeoutKind = "idle"
	ControlTimeoutMax  ControlTimeoutKind = "max_duration"
)

// ControlTimeoutError wraps context.DeadlineExceeded while distinguishing an
// unresponsive upstream stall (idle) from an active loop that exhausted the
// whole control session wall-clock ceiling (max_duration).
type ControlTimeoutError struct {
	Kind    ControlTimeoutKind
	Timeout time.Duration
}

func (e *ControlTimeoutError) Error() string {
	if e.Kind == ControlTimeoutMax {
		return fmt.Sprintf("%s: control session exceeded %s budget", context.DeadlineExceeded, e.Timeout)
	}
	return fmt.Sprintf("%s: idle %s without model progress", context.DeadlineExceeded, e.Timeout)
}

func (e *ControlTimeoutError) Unwrap() error {
	return context.DeadlineExceeded
}

type activityTimeoutContext struct {
	parent       context.Context
	hardDeadline time.Time
	hasDeadline  bool
	idleTimeout  time.Duration
	maxDuration  time.Duration

	mu         sync.Mutex
	done       chan struct{}
	err        error
	timeoutErr *ControlTimeoutError
	idleTimer  *time.Timer
	maxTimer   *time.Timer
	closed     bool
}

func newActivityTimeoutContext(parent context.Context, idleTimeout, maxDuration time.Duration) (*activityTimeoutContext, func()) {
	c := &activityTimeoutContext{
		parent:      parent,
		idleTimeout: idleTimeout,
		maxDuration: maxDuration,
		done:        make(chan struct{}),
	}
	if maxDuration > 0 {
		c.hardDeadline = time.Now().Add(maxDuration)
		c.hasDeadline = true
	}
	if pd, ok := parent.Deadline(); ok {
		if !c.hasDeadline || pd.Before(c.hardDeadline) {
			c.hardDeadline = pd
			c.hasDeadline = true
		}
	}
	if pErr := parent.Err(); pErr != nil {
		c.closed = true
		c.err = pErr
		close(c.done)
		return c, func() {}
	}
	if idleTimeout > 0 {
		c.idleTimer = time.AfterFunc(idleTimeout, func() {
			c.expire(ControlTimeoutIdle, idleTimeout)
		})
	}
	if maxDuration > 0 {
		c.maxTimer = time.AfterFunc(maxDuration, func() {
			c.expire(ControlTimeoutMax, maxDuration)
		})
	}
	stopParent := context.AfterFunc(parent, func() {
		c.cancelFromParent(parent.Err())
	})
	stop := func() {
		stopParent()
		c.mu.Lock()
		if c.idleTimer != nil {
			c.idleTimer.Stop()
		}
		if c.maxTimer != nil {
			c.maxTimer.Stop()
		}
		c.mu.Unlock()
	}
	return c, stop
}

func (c *activityTimeoutContext) Deadline() (time.Time, bool) {
	return c.hardDeadline, c.hasDeadline
}

func (c *activityTimeoutContext) Done() <-chan struct{} {
	return c.done
}

func (c *activityTimeoutContext) Err() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.err
}

func (c *activityTimeoutContext) Value(key any) any {
	return c.parent.Value(key)
}

func (c *activityTimeoutContext) Touch() {
	if c == nil || c.idleTimeout <= 0 {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed || c.idleTimer == nil {
		return
	}
	c.idleTimer.Reset(c.idleTimeout)
}

func (c *activityTimeoutContext) TimeoutError() *ControlTimeoutError {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.timeoutErr
}

func (c *activityTimeoutContext) expire(kind ControlTimeoutKind, d time.Duration) {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	c.closed = true
	c.err = context.DeadlineExceeded
	c.timeoutErr = &ControlTimeoutError{Kind: kind, Timeout: d}
	if c.idleTimer != nil {
		c.idleTimer.Stop()
	}
	if c.maxTimer != nil {
		c.maxTimer.Stop()
	}
	close(c.done)
	c.mu.Unlock()
}

func (c *activityTimeoutContext) cancelFromParent(err error) {
	if err == nil {
		err = context.Canceled
	}
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	c.closed = true
	c.err = err
	if c.idleTimer != nil {
		c.idleTimer.Stop()
	}
	if c.maxTimer != nil {
		c.maxTimer.Stop()
	}
	close(c.done)
	c.mu.Unlock()
}

func isControlProgressEvent(eventType string) bool {
	switch eventType {
	case "agent_start", "turn_start", "message_start", "message_update", "message_end",
		"tool_execution_start", "tool_execution_update", "tool_execution_end",
		"compaction_start", "compaction_end", "auto_retry_start", "auto_retry_end",
		"model_failover", "segment_wrapup_start", "session_metrics":
		return true
	default:
		return false
	}
}

// RunNativeControl uses the same Pi SDK for planner/reviewer/decomposer/consolidation
// tool loops. Its only tools are the explicit task-local catalog; it cannot discover
// user extensions. Long multi-turn sessions stay alive while streaming/executing tools
// and enter Pi's native wrapup window instead of getting abruptly killed at 5 minutes.
func RunNativeControl(ctx context.Context, cfg *config.Config, storageKey, instruction string, native agentruntime.NativeWorkflow, definitions []agentruntime.Tool, execute agentruntime.ToolExecutor, emit func(agentruntime.Event)) (*agentruntime.Result, error) {
	limits := resolveControlLimits(ctx)
	if native.CompletionTool != "" {
		if native.WrapupPrompt == "" {
			native.WrapupPrompt = "本轮控制会话即将到达回合或时间上限，禁止继续调用查询工具；请立即基于已掌握的上下文调用 " + native.CompletionTool + " 提交结构化结果（禁止返回纯文本 JSON）。"
		}
		if native.WrapupTurns <= 0 {
			native.WrapupTurns = limits.WrapupTurns
		}
		if native.SegmentSeconds <= 0 {
			seg := limits.SegmentSeconds
			if pd, ok := ctx.Deadline(); ok {
				if rem := time.Until(pd); rem > 30*time.Second {
					if scaled := int((rem * 2 / 3).Seconds()); scaled > 0 && scaled < seg {
						seg = scaled
					}
				}
			}
			native.SegmentSeconds = seg
		}
	}

	readOnlyTools := make(map[string]bool, len(definitions))
	for _, def := range definitions {
		if def.Name != native.CompletionTool && def.Annotations != nil && def.Annotations["readOnlyHint"] {
			readOnlyTools[def.Name] = true
		}
	}

	actCtx, stopWatchdog := newActivityTimeoutContext(ctx, limits.IdleTimeout, limits.MaxDuration)
	defer stopWatchdog()

	var wrappingUp atomic.Bool
	wrappedEmit := func(e agentruntime.Event) {
		if isControlProgressEvent(e.Type) {
			actCtx.Touch()
		}
		if e.Type == "segment_wrapup_start" {
			wrappingUp.Store(true)
		}
		if emit != nil {
			emit(e)
		}
	}
	wrappedExecute := execute
	if execute != nil {
		wrappedExecute = func(callCtx context.Context, call agentruntime.ToolCall) (agentruntime.ToolResult, error) {
			actCtx.Touch()
			defer actCtx.Touch()
			if wrappingUp.Load() && native.CompletionTool != "" && readOnlyTools[call.Name] {
				return agentruntime.ToolResult{}, fmt.Errorf("本轮控制会话已进入收尾窗口，禁止继续调用只读查询工具 %s；请立即基于已有信息调用 %s 提交结构化结果", call.Name, native.CompletionTool)
			}
			return execute(callCtx, call)
		}
	}

	primaryModel := piModelConfig(cfg.OpenAI, nil, storageKey)
	annotatePiModelChannel(cfg, cfg.OpenAI, &primaryModel)
	req := agentruntime.Request{
		RunID:          uuid.NewString(),
		SystemPrompt:   instruction,
		Message:        "Continue the assessment using the latest host state. Submit a structured decision with the provided tool.",
		Model:          primaryModel,
		Tools:          definitions,
		SessionDir:     filepath.Join(cfg.AgentSessionDir(), "deep-assessments", agentruntime.ConversationStorageKey(storageKey)),
		MaxTurns:       limits.MaxTurns,
		NativeWorkflow: &native,
	}
	req.RetryMax = cfg.MultiAgent.Runtime.ModelRetryMaxRetries
	req.RetryMaxDelayMS = cfg.MultiAgent.Runtime.ModelRetryMaxBackoffSec * 1000
	req.FallbackModels = buildPiFailoverModels(cfg, cfg.OpenAI, nil, storageKey)
	runner := agentruntime.Runner{
		Engine:     cfg.AgentRuntime.Engine,
		NodePath:   cfg.AgentRuntime.NodePath,
		WorkerPath: cfg.AgentRuntime.WorkerPath,
		RustBinary: cfg.AgentRuntime.RustBinary,
	}
	res, err := runner.Run(actCtx, req, wrappedExecute, wrappedEmit, nil)
	if te := actCtx.TimeoutError(); te != nil && ctx.Err() == nil {
		return res, te
	}
	return res, err
}
