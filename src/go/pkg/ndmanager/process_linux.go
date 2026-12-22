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
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

// Process is a program nd-manager was asked to start. nd-manager owns it: it is not a child of this process, and its
// pid is not exposed because nothing here can keep it from being reused. All methods are safe for concurrent use.
type Process struct {
	program string
	status  *os.File

	answered chan struct{} // closed once startErr is set
	startErr error

	done       chan struct{} // closed once waitStatus and err are set
	waitStatus syscall.WaitStatus
	err        error
}

// follow reads the status of a program on its own goroutine, which ends with the program or with nd-manager. An answer
// is due by deadline.
func follow(program string, status *os.File, deadline time.Time) *Process {
	p := &Process{
		program:  program,
		status:   status,
		answered: make(chan struct{}),
		done:     make(chan struct{}),
	}
	go func() {
		defer close(p.done)
		// Also makes nd-manager stop a program that it starts too late or that it no longer reports on.
		defer p.status.Close()
		lines := bufio.NewReader(p.status)
		p.startErr = p.readAnswer(lines, deadline)
		close(p.answered)
		if p.err = p.startErr; p.err == nil {
			p.waitStatus, p.err = p.readExit(lines)
		}
	}()
	return p
}

// Started waits for nd-manager's answer. It returns nil once the program runs, and otherwise a *RefusedError, ErrGone,
// ErrProtocol or ErrNoAnswer: the program does not run, or is being stopped. It returns the error of ctx if that ends
// first, which does not stop the program.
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

// Wait returns the wait status of the program once it has exited, as wait(2) would report it. It returns an error of
// Started if the program was not started, and ErrGone or ErrProtocol if nd-manager will not report the exit.
func (p *Process) Wait() (syscall.WaitStatus, error) {
	<-p.done
	return p.waitStatus, p.err
}

func (p *Process) readAnswer(lines *bufio.Reader, deadline time.Time) error {
	if err := p.status.SetReadDeadline(deadline); err != nil {
		return err
	}
	st, err := readStatus(lines)
	switch {
	case errors.Is(err, os.ErrDeadlineExceeded):
		return ErrNoAnswer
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
	return p.status.SetReadDeadline(time.Time{})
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
	line, err := lines.ReadBytes('\n')
	switch {
	case errors.Is(err, os.ErrDeadlineExceeded):
		return status{}, err
	case errors.Is(err, io.EOF) && len(line) == 0:
		return status{}, ErrGone
	case err != nil:
		// Half a status says nothing for certain.
		return status{}, fmt.Errorf("%w: read status: %w", ErrGone, err)
	}
	return parseStatus(line)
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
	return status{}, fmt.Errorf("%w: invalid status %q", ErrProtocol, line)
}
