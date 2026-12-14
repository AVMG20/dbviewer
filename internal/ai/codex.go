package ai

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os/exec"
	"strings"
	"sync"
	"time"

	"dbviewer/internal/model"
)

// CodexClient runs AI prompts through the Codex CLI (`codex exec`).
type CodexClient struct {
	// Binary overrides the path to `codex` (empty = auto-detect).
	Binary string
}

// NewCodexClient returns a Codex CLI client.
func NewCodexClient() *CodexClient { return &CodexClient{} }

// FindCodexBinary locates the `codex` executable.
func FindCodexBinary() (string, error) {
	return findCLI("codex", "Codex CLI (codex)", ".codex/bin/codex")
}

func (c *CodexClient) binary() (string, error) {
	if strings.TrimSpace(c.Binary) != "" {
		return c.Binary, nil
	}
	return FindCodexBinary()
}

// Models lists the models Codex offers (`codex debug models`, visible ones only).
func (c *CodexClient) Models(ctx context.Context) ([]model.AIModel, error) {
	bin, err := c.binary()
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bin, "debug", "models")
	cmd.Dir = agyWorkDir()
	cmd.Env = agyEnv()
	configureAgyCmd(cmd)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		if ctx.Err() != nil {
			if errors.Is(ctx.Err(), context.DeadlineExceeded) {
				return nil, model.Errf(model.ErrNotConnected, "Codex CLI (codex debug models) timed out")
			}
			return nil, model.Errf(model.ErrCanceled, "canceled")
		}
		return nil, model.Errf(model.ErrNotConnected, "Codex CLI: %s", agyErrorLine(stderr.String(), stdout.String(), err.Error()))
	}
	list, err := ParseCodexModels(stdout.Bytes())
	if err != nil {
		return nil, model.Errf(model.ErrInternal, "Codex CLI: could not read the model list: %v", err)
	}
	return list, nil
}

var (
	codexModelsMu sync.Mutex
	codexModels   []model.AIModel
	codexModelsAt time.Time
)

// cachedModels returns Models, cached for 10 minutes.
func (c *CodexClient) cachedModels(ctx context.Context) ([]model.AIModel, error) {
	codexModelsMu.Lock()
	if codexModels != nil && time.Since(codexModelsAt) < 10*time.Minute {
		list := codexModels
		codexModelsMu.Unlock()
		return list, nil
	}
	codexModelsMu.Unlock()
	list, err := c.Models(ctx)
	if err != nil {
		return nil, err
	}
	codexModelsMu.Lock()
	codexModels, codexModelsAt = list, time.Now()
	codexModelsMu.Unlock()
	return list, nil
}

// ParseCodexModels parses the JSON of `codex debug models` ({"models":[{slug, display_name,
// description, visibility}]}), keeping the models Codex lists in its own picker.
func ParseCodexModels(data []byte) ([]model.AIModel, error) {
	type entry struct {
		Slug        string `json:"slug"`
		DisplayName string `json:"display_name"`
		Description string `json:"description"`
		Visibility  string `json:"visibility"`
	}
	var wrapped struct {
		Models []entry `json:"models"`
	}
	var entries []entry
	if err := json.Unmarshal(data, &wrapped); err == nil && wrapped.Models != nil {
		entries = wrapped.Models
	} else if err := json.Unmarshal(data, &entries); err != nil {
		return nil, err
	}
	var list []model.AIModel
	for _, e := range entries {
		if e.Slug == "" || (e.Visibility != "" && e.Visibility != "list") {
			continue
		}
		label := e.DisplayName
		if label == "" {
			label = e.Slug
		}
		if e.Description != "" {
			label += " — " + strings.TrimSuffix(e.Description, ".")
		}
		list = append(list, model.AIModel{Name: e.Slug, Label: label})
	}
	return list, nil
}

// Chat runs a prompt through `codex exec` (read-only sandbox, ephemeral session, JSON
// events). Codex reports the answer as a whole, so onChunk gets "thinking" until it arrives.
func (c *CodexClient) Chat(ctx context.Context, modelName string, msgs []Message, retry bool, onChunk func(content string, thinking bool)) (string, error) {
	bin, err := c.binary()
	if err != nil {
		return "", err
	}
	dir := agyWorkDir()
	args := []string{
		"exec",
		"--json",
		"--ephemeral",
		"--skip-git-repo-check",
		"--sandbox", "read-only",
		"--cd", dir,
	}
	m := strings.TrimSpace(modelName)
	if m == "" {
		// the CLI's configured default is not always available to the account: use the
		// first model Codex lists instead
		if list, err := c.cachedModels(ctx); err == nil && len(list) > 0 {
			m = list[0].Name
		}
		if ctx.Err() != nil {
			return "", model.Errf(model.ErrCanceled, "canceled")
		}
	}
	if m != "" {
		args = append(args, "--model", m)
	}
	args = append(args, "-") // prompt from stdin
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = dir
	cmd.Env = agyEnv()
	cmd.Stdin = strings.NewReader(FormatAgyPrompt(msgs, retry))
	configureAgyCmd(cmd)

	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return "", model.Wrap(model.ErrInternal, err)
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Start(); err != nil {
		return "", model.Errf(model.ErrNotConnected, "Codex CLI: %v", err)
	}
	if onChunk != nil {
		onChunk("", true)
	}
	reply, streamErr := parseCodexStream(stdout, onChunk)
	_, _ = io.Copy(io.Discard, stdout) // read to EOF before Wait (the parser may stop early on an error)
	waitErr := cmd.Wait()

	if ctx.Err() != nil {
		return reply, model.Errf(model.ErrCanceled, "canceled")
	}
	if streamErr != nil {
		return reply, streamErr
	}
	if waitErr != nil {
		return reply, cliError("Codex CLI", agyErrorLine(stderr.String(), waitErr.Error()))
	}
	return reply, nil
}

type codexEvent struct {
	Type string `json:"type"`
	Item *struct {
		Type    string `json:"type"`
		Text    string `json:"text"`
		Message string `json:"message"`
	} `json:"item"`
	Message string `json:"message"`
	Error   *struct {
		Message string `json:"message"`
	} `json:"error"`
}

func parseCodexStream(r io.Reader, onChunk func(content string, thinking bool)) (string, error) {
	var reply, lastErr string
	var nonJSON []string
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
		var ev codexEvent
		if err := json.Unmarshal(line, &ev); err != nil {
			continue
		}
		switch ev.Type {
		case "item.completed", "item.updated":
			if ev.Item != nil && ev.Item.Type == "agent_message" && ev.Item.Text != "" {
				reply = ev.Item.Text
				if onChunk != nil {
					onChunk(reply, false)
				}
			}
		case "turn.failed":
			msg := "request failed"
			if ev.Error != nil && ev.Error.Message != "" {
				msg = ev.Error.Message
			}
			return reply, cliError("Codex CLI", firstNonEmptyLine(msg))
		case "error":
			// may be a transient notice (reconnecting…): only fatal when no answer follows
			if ev.Message != "" {
				lastErr = ev.Message
			}
		}
	}
	if err := sc.Err(); err != nil {
		return reply, model.Wrap(model.ErrInternal, fmt.Errorf("reading Codex CLI response: %w", err))
	}
	if reply == "" && lastErr != "" {
		return "", cliError("Codex CLI", firstNonEmptyLine(lastErr))
	}
	if reply == "" && len(nonJSON) > 0 {
		return "", cliError("Codex CLI", agyErrorLine(strings.Join(nonJSON, "\n")))
	}
	return reply, nil
}
