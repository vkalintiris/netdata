// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

// Process is a program nd-manager was asked to start. nd-manager owns it: it is not a child of this process, and its
// pid is not exposed because nothing here can keep it from being reused. All methods are safe for concurrent use.
type Process struct {
	program string
	status  *os.File

	answerOnce sync.Once
	answered   chan struct{} // closed once startErr is set
	startErr   error

	done       chan struct{} // closed once waitStatus and err are set
	waitStatus syscall.WaitStatus
	err        error
}

// maxStatusLine is the longest status the client of the Agent accepts too.
const maxStatusLine = 64 << 10

// follow reads the status of a program on its own goroutine, which ends with the program or with nd-manager. An answer
// is due by deadline.
func follow(program string, status *os.File, deadline time.Time) *Process {
	p := &Process{
		program:  program,
		status:   status,
		answered: make(chan struct{}),
		done:     make(chan struct{}),
	}
	// A late answer still counts, because only nd-manager knows whether the program runs. So the status stays open, and
	// the stop asked for here ends a program that starts after all.
	late := time.AfterFunc(time.Until(deadline), func() {
		if p.answer(ErrNoAnswer) {
			p.Stop()
		}
	})
	go func() {
		defer close(p.done)
		// Also makes nd-manager stop a program that it no longer reports on.
		defer p.status.Close()
		defer late.Stop()
		lines := bufio.NewReader(p.status)
		p.err = p.readAnswer(lines)
		p.answer(p.err)
		if p.err == nil {
			p.waitStatus, p.err = p.readExit(lines)
		}
	}()
	return p
}

// answer sets the result of Started and reports whether this call did: only the first one does.
func (p *Process) answer(err error) (first bool) {
	p.answerOnce.Do(func() {
		p.startErr = err
		close(p.answered)
		first = true
	})
	return first
}

// Started waits for nd-manager's answer. It returns nil once the program runs, and otherwise a *RefusedError, ErrGone,
// ErrProtocol or ErrNoAnswer. After ErrNoAnswer the program may still start; it is stopped then, and Wait tells how that
// ended. Started returns the error of ctx if that ends first, which does not stop the program.
func (p *Process) Started(ctx context.Context) error {
	select {
	case <-p.answered:
		return p.startErr
	case <-ctx.Done():
		return ctx.Err()
	}
}

// Stop asks nd-manager to stop the program, now or as soon as it has started: SIGTERM to its process group, and SIGKILL
// if it has not exited after the time the policy gives it. Wait still reports the exit.
func (p *Process) Stop() {
	// This fails only if the status is closed already, and then there is nothing to stop.
	if conn, err := p.status.SyscallConn(); err == nil {
		_ = conn.Control(func(fd uintptr) { _ = unix.Shutdown(int(fd), unix.SHUT_WR) })
	}
}

// Done is closed when Wait has a result.
func (p *Process) Done() <-chan struct{} { return p.done }

// Wait returns the wait status of the program once it has exited, as wait(2) would report it. It returns a *RefusedError
// if the program was not started, and ErrGone or ErrProtocol if nd-manager will not report the exit. It does not return
// ErrNoAnswer: it waits until nd-manager says what became of the program, or ends.
func (p *Process) Wait() (syscall.WaitStatus, error) {
	<-p.done
	return p.waitStatus, p.err
}

func (p *Process) readAnswer(lines *bufio.Reader) error {
	st, err := readStatus(lines)
	switch {
	case err != nil:
		return err
	case st.kind == statusRefused:
		return &RefusedError{
			Program: p.program,
			Reason:  st.reason,
		}
	case st.kind != statusStarted:
		return fmt.Errorf("%w: '%s' before '%s'", ErrProtocol, st.kind, statusStarted)
	}
	return nil
}

func (p *Process) readExit(lines *bufio.Reader) (syscall.WaitStatus, error) {
	st, err := readStatus(lines)
	if err != nil {
		return 0, err
	}
	if st.kind != statusExited {
		return 0, fmt.Errorf("%w: '%s' after '%s'", ErrProtocol, st.kind, statusStarted)
	}
	return st.waitStatus, nil
}

const (
	statusStarted = "started"
	statusRefused = "refused"
	statusExited  = "exited"
)

type status struct {
	kind       string
	reason     string             // of statusRefused
	waitStatus syscall.WaitStatus // of statusExited
}

func readStatus(lines *bufio.Reader) (status, error) {
	var line []byte
	for {
		part, err := lines.ReadSlice('\n')
		if len(line)+len(part) > maxStatusLine {
			return status{}, fmt.Errorf("%w: a status has more than %d bytes", ErrProtocol, maxStatusLine)
		}
		line = append(line, part...)
		switch {
		case err == nil:
			return parseStatus(line)
		case errors.Is(err, bufio.ErrBufferFull):
			continue
		case errors.Is(err, io.EOF) && len(line) == 0:
			return status{}, ErrGone
		}
		// Half a status says nothing for certain.
		return status{}, fmt.Errorf("%w: read status: %w", ErrGone, err)
	}
}

// parseStatus parses {"started":{"pid":N}}, {"refused":{"reason":"..."}} or {"exited":{"wait_status":N}}.
func parseStatus(line []byte) (status, error) {
	var message map[string]struct {
		Pid        int32   `json:"pid"`
		Reason     *string `json:"reason"`
		WaitStatus *int32  `json:"wait_status"`
	}
	if err := json.Unmarshal(line, &message); err != nil {
		return status{}, fmt.Errorf("%w: %w", ErrProtocol, err)
	}
	if len(message) == 1 {
		for kind, body := range message {
			switch {
			case kind == statusStarted && body.Pid > 0:
				return status{kind: kind}, nil
			case kind == statusRefused && body.Reason != nil:
				return status{kind: kind, reason: *body.Reason}, nil
			case kind == statusExited && body.WaitStatus != nil && *body.WaitStatus >= 0:
				if ws := syscall.WaitStatus(*body.WaitStatus); ws.Exited() || ws.Signaled() {
					return status{kind: kind, waitStatus: ws}, nil
				}
			}
		}
	}
	return status{}, fmt.Errorf("%w: invalid status %.200q", ErrProtocol, line)
}
