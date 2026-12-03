package main

import (
	"encoding/json"
	"fmt"
	"sync"

	"tailscale.com/ipn"
)

// store is the node's ipn.StateStore. tsnet writes its keys and profile through it; the
// whole map is one blob, so yardd can keep it in the Keychain and hand it back at the next
// start. seq counts writes since this store began, so Rust asks only for what is new.
type store struct {
	mu    sync.Mutex
	state map[ipn.StateKey][]byte
	seq   uint64
}

func newStore(blob []byte) (*store, error) {
	s := &store{state: map[ipn.StateKey][]byte{}}
	if len(blob) > 0 {
		if err := json.Unmarshal(blob, &s.state); err != nil {
			return nil, fmt.Errorf("the saved node state does not read: %v", err)
		}
	}
	return s, nil
}

func (s *store) ReadState(id ipn.StateKey) ([]byte, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	bs, ok := s.state[id]
	if !ok {
		return nil, ipn.ErrStateNotExist
	}
	return append([]byte(nil), bs...), nil
}

func (s *store) WriteState(id ipn.StateKey, bs []byte) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if bs == nil {
		delete(s.state, id)
	} else {
		s.state[id] = append([]byte(nil), bs...)
	}
	s.seq++
	return nil
}

// snapshot is the write count and the whole state as one blob.
func (s *store) snapshot() (uint64, []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	blob, err := json.Marshal(s.state)
	if err != nil {
		return s.seq, nil
	}
	return s.seq, blob
}
