package ai

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os/exec"
	"strings"

	"dbviewer/internal/model"
)

// DefaultClaudeModel is the default Claude Code CLI model alias.
const DefaultClaudeModel = "sonnet"

// ClaudeModels are the model aliases offered for the Claude Code CLI (`claude --model`).
// Aliases always resolve to the newest model of the family.
var ClaudeModels = []model.AIModel{
	{Name: "haiku", Label: "Claude Haiku (fastest)"},
	{Name: "sonnet", Label: "Claude Sonnet"},
	{Name: "opus", Label: "Claude Opus"},
}

// ClaudeClient runs AI prompts through the Claude Code CLI (`claude -p`).
type ClaudeClient struct {
	// Binary overrides the path to `claude` (empty = auto-detect).
	Binary string
}

// NewClaudeClient returns a Claude Code CLI client.
func NewClaudeClient() *ClaudeClient { return &ClaudeClient{} }

// FindClaudeBinary locates the `claude` executable.
func FindClaudeBinary() (string, error) {
	return findCLI("claude", "Claude Code CLI (claude)", ".claude/local/claude")
}

func (c *ClaudeClient) binary() (string, error) {
	if strings.TrimSpace(c.Binary) != "" {
		return c.Binary, nil
	}
	return FindClaudeBinary()
}

// Models returns the Claude model aliases (after checking that `claude` is installed).
func (c *ClaudeClient) Models(_ context.Context) ([]model.AIModel, error) {
	if _, err := c.binary(); err != nil {
		return nil, err
	}
	return append([]model.AIModel(nil), ClaudeModels...), nil
}

// SplitPrompt separates the system messages (instructions) from the conversation, for
// CLIs that take a system prompt and a user prompt.
func SplitPrompt(msgs []Message, retry bool) (system, prompt string) {
	var sys, b strings.Builder
	sys.WriteString("Answer directly in plain text only. You have no tools: do not try to read files or run commands. Everything you need is provided in the prompt.")
	for _, m := range msgs {
		content := strings.TrimSpace(m.Content)
		if content == "" {
			continue
		}
		switch m.Role {
		case "system":
			sys.WriteString("\n\n")
			sys.WriteString(content)
		case "assistant":
			b.WriteString("Assistant:\n")
			b.WriteString(content)
			b.WriteString("\n\n")
		default:
			b.WriteString(content)
			b.WriteString("\n\n")
		}
	}
	if retry {
		b.WriteString("Provide an alternative answer if appropriate.\n")
	}
	return sys.String(), strings.TrimSpace(b.String())
}

// Chat runs a prompt through `claude -p` in streaming JSON mode, without tools, MCP
// servers or session persistence. onChunk receives the accumulated content so far and
// whether the model is still thinking.
func (c *ClaudeClient) Chat(ctx context.Context, modelName string, msgs []Message, retry bool, onChunk func(content string, thinking bool)) (string, error) {
	bin, err := c.binary()
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(modelName) == "" {
		modelName = DefaultClaudeModel
	}
	system, prompt := SplitPrompt(msgs, retry)
	args := []string{
		"-p",
		"--model", modelName,
		"--output-format", "stream-json",
		"--verbose",
		"--include-partial-messages",
		"--tools", "",
		"--strict-mcp-config",
		"--disable-slash-commands",
		"--no-session-persistence",
		"--system-prompt", system,
	}
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = agyWorkDir()
	cmd.Env = agyEnv()
	cmd.Stdin = strings.NewReader(prompt)
	configureAgyCmd(cmd)

	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return "", model.Wrap(model.ErrInternal, err)
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Start(); err != nil {
		return "", model.Errf(model.ErrNotConnected, "Claude Code CLI: %v", err)
	}
	reply, streamErr := parseClaudeStream(stdout, onChunk)
	_, _ = io.Copy(io.Discard, stdout) // read to EOF before Wait (the parser may stop early on an error)
	waitErr := cmd.Wait()

	if ctx.Err() != nil {
		return reply, model.Errf(model.ErrCanceled, "canceled")
	}
	if streamErr != nil {
		return reply, streamErr
	}
	if waitErr != nil {
		msg := agyErrorLine(stderr.String(), waitErr.Error())
		return reply, cliError("Claude Code CLI", msg)
	}
	return reply, nil
}

type claudeStreamEvent struct {
	Type  string `json:"type"`
	Event *struct {
		Type         string `json:"type"`
		ContentBlock *struct {
			Type string `json:"type"`
		} `json:"content_block"`
		Delta *struct {
			Type string `json:"type"`
			Text string `json:"text"`
		} `json:"delta"`
	} `json:"event"`
	IsError bool   `json:"is_error"`
	Result  string `json:"result"`
}

func parseClaudeStream(r io.Reader, onChunk func(content string, thinking bool)) (string, error) {
	var content strings.Builder
	var nonJSON []string
	var final string
	gotResult := false

	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 64*1024), 8*1024*1024)
	for sc.Scan() {
		line := bytes.TrimSpace(sc.Bytes())
		if len(line) == 0 {
			continue
		}
		if line[0] != '{' {
			nonJSON = append(nonJSON, string(line))
			continue
		}
		var ev claudeStreamEvent
		if err := json.Unmarshal(line, &ev); err != nil {
			continue
		}
		switch ev.Type {
		case "stream_event":
			if ev.Event == nil {
				continue
			}
			switch ev.Event.Type {
			case "content_block_start":
				if ev.Event.ContentBlock != nil && ev.Event.ContentBlock.Type == "thinking" && content.Len() == 0 && onChunk != nil {
					onChunk("", true)
				}
			case "content_block_delta":
				if ev.Event.Delta != nil && ev.Event.Delta.Type == "text_delta" && ev.Event.Delta.Text != "" {
					content.WriteString(ev.Event.Delta.Text)
					if onChunk != nil {
						onChunk(content.String(), false)
					}
				}
			}
		case "result":
			gotResult = true
			if ev.IsError {
				return content.String(), cliError("Claude Code CLI", firstNonEmptyLine(ev.Result, "request failed"))
			}
			final = ev.Result
		}
	}
	if err := sc.Err(); err != nil {
		return content.String(), model.Wrap(model.ErrInternal, fmt.Errorf("reading Claude Code CLI response: %w", err))
	}
	out := content.String()
	if out == "" && final != "" {
		out = final
		if onChunk != nil {
			onChunk(out, false)
		}
	}
	if out == "" && !gotResult && len(nonJSON) > 0 {
		return "", cliError("Claude Code CLI", agyErrorLine(strings.Join(nonJSON, "\n")))
	}
	return out, nil
}

// cliError maps a CLI's error message to an error code: unknown models are not_found
// (fixed in Settings), login problems not_connected.
func cliError(label, msg string) error {
	msg = strings.TrimRight(strings.TrimSpace(msg), ".")
	l := strings.ToLower(msg)
	switch {
	case isAgyModelError(msg) || strings.Contains(l, "issue with the selected model") || strings.Contains(l, "model is not supported") ||
		(strings.Contains(l, "model") && (strings.Contains(l, "not found") || strings.Contains(l, "does not exist"))):
		return model.Errf(model.ErrNotFound, "%s: %s. Pick an available model in Settings → AI.", label, msg)
	case strings.Contains(l, "not logged in") || strings.Contains(l, "login") || strings.Contains(l, "not authenticated") || strings.Contains(l, "unauthorized"):
		return model.Errf(model.ErrNotConnected, "%s: %s", label, msg)
	}
	return model.Errf(model.ErrInternal, "%s: %s", label, msg)
}
