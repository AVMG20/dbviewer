package ai

import (
	"errors"
	"strings"
	"testing"

	"dbviewer/internal/model"
)

func TestParseClaudeStream(t *testing.T) {
	raw := `{"type":"system","subtype":"init"}
{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}}
{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Paid "}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"orders"}}}
{"type":"result","subtype":"success","is_error":false,"result":"Paid orders"}
`
	var thinking bool
	var last string
	got, err := parseClaudeStream(strings.NewReader(raw), func(c string, th bool) {
		thinking = thinking || th
		last = c
	})
	if err != nil || got != "Paid orders" || last != "Paid orders" || !thinking {
		t.Fatalf("got %q err %v last %q thinking %v", got, err, last, thinking)
	}

	bad := `{"type":"result","subtype":"success","is_error":true,"result":"There's an issue with the selected model (nope)."}`
	_, err = parseClaudeStream(strings.NewReader(bad), nil)
	var e *model.AppError
	if !errors.As(err, &e) || e.Code != model.ErrNotFound {
		t.Fatalf("want not_found, got %v", err)
	}
}

func TestParseCodexStream(t *testing.T) {
	raw := `{"type":"thread.started","thread_id":"x"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Paid orders"}}
{"type":"turn.completed","usage":{}}
`
	got, err := parseCodexStream(strings.NewReader(raw), nil)
	if err != nil || got != "Paid orders" {
		t.Fatalf("got %q err %v", got, err)
	}
	bad := `{"type":"error","message":"The 'nope' model is not supported when using Codex with a ChatGPT account."}
{"type":"turn.failed","error":{"message":"The 'nope' model is not supported when using Codex with a ChatGPT account."}}`
	_, err = parseCodexStream(strings.NewReader(bad), nil)
	var e *model.AppError
	if !errors.As(err, &e) || e.Code != model.ErrNotFound {
		t.Fatalf("want not_found, got %v", err)
	}
}

func TestParseCodexModels(t *testing.T) {
	raw := `{"models":[{"slug":"gpt-hidden","display_name":"Hidden","visibility":"hide"},{"slug":"gpt-6-luna","display_name":"GPT-6-Luna","description":"Fast and affordable model.","visibility":"list"}]}`
	got, err := ParseCodexModels([]byte(raw))
	if err != nil || len(got) != 1 || got[0].Name != "gpt-6-luna" || got[0].Label != "GPT-6-Luna — Fast and affordable model" {
		t.Fatalf("got %+v err %v", got, err)
	}
}

func TestSplitPrompt(t *testing.T) {
	sys, p := SplitPrompt([]Message{{Role: "system", Content: "Write SQLite SQL."}, {Role: "user", Content: "Count orders."}}, true)
	if !strings.Contains(sys, "Write SQLite SQL.") || strings.Contains(p, "Write SQLite") || !strings.HasPrefix(p, "Count orders.") || !strings.Contains(p, "alternative") {
		t.Fatalf("sys %q prompt %q", sys, p)
	}
}
