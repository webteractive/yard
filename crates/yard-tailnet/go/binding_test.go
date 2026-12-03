package main

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"tailscale.com/ipn"
)

func TestStoreKeepsEveryWriteAndCountsThem(t *testing.T) {
	s, err := newStore(nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.ReadState("_machinekey"); !errors.Is(err, ipn.ErrStateNotExist) {
		t.Fatalf("an empty store reads %v", err)
	}
	if seq, _ := s.snapshot(); seq != 0 {
		t.Fatalf("an empty store starts at %d", seq)
	}
	if err := s.WriteState("_machinekey", []byte("m")); err != nil {
		t.Fatal(err)
	}
	if err := s.WriteState("profile", []byte("p")); err != nil {
		t.Fatal(err)
	}
	seq, blob := s.snapshot()
	if seq != 2 {
		t.Fatalf("two writes counted as %d", seq)
	}

	again, err := newStore(blob)
	if err != nil {
		t.Fatal(err)
	}
	for k, want := range map[ipn.StateKey]string{"_machinekey": "m", "profile": "p"} {
		got, err := again.ReadState(k)
		if err != nil || string(got) != want {
			t.Fatalf("%s: %q, %v", k, got, err)
		}
	}
	if seq, _ := again.snapshot(); seq != 0 {
		t.Fatalf("a store started from a blob has nothing new: %d", seq)
	}
}

func TestStoreRefusesAGarbledBlob(t *testing.T) {
	if _, err := newStore([]byte("{not json")); err == nil {
		t.Fatal("a garbled blob was accepted")
	}
}

func TestRedactDropsLoginURLs(t *testing.T) {
	for _, line := range []string{
		"To authenticate, visit:\n\n\thttps://login.tailscale.com/a/abc123\n",
		"auth url https://login.tailscale.com/a/abc123?x=1, waiting",
		"https://login.tailscale.com/admin/machines/xyz",
		"go to: HTTPS://Login.Tailscale.COM/a/abc123",
		"go to: http://login.tailscale.com/a/abc123",
		"control at https://controlplane.example/a/abc123 now",
	} {
		got := redact(line)
		if strings.Contains(strings.ToLower(got), "login.tailscale.com") || strings.Contains(got, "abc123") {
			t.Fatalf("%q came out as %q", line, got)
		}
		if !strings.Contains(got, "<login link>") {
			t.Fatalf("%q lost its placeholder: %q", line, got)
		}
	}
	if got := redact("magicsock: disco: node [abc] now active"); got != "magicsock: disco: node [abc] now active" {
		t.Fatalf("a plain line changed: %q", got)
	}
}

// Funnel would put a share on the internet (sharing spec §2): no code path may name it.
func TestNoFunnel(t *testing.T) {
	files, err := filepath.Glob("*.go")
	if err != nil {
		t.Fatal(err)
	}
	for _, f := range files {
		if strings.HasSuffix(f, "_test.go") {
			continue
		}
		src, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(string(src), "Funnel") {
			t.Fatalf("%s names Funnel", f)
		}
	}
}
