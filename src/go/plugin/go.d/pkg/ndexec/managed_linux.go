// SPDX-License-Identifier: GPL-3.0-or-later

package ndexec

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"syscall"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
)

// manager is nil unless nd-manager started this process with a channel to it.
var manager *ndmanager.Client

// InitManager takes the channel to nd-manager, if this process inherited one, and clears the ambient capabilities, which
// nd-manager also grants to programs that get no channel. Call it once, first thing in main: until then, programs this
// process starts would inherit both.
//
// An error leaves the process usable: either the channel is unusable, and nothing is managed, or this binary was built
// with cgo and cannot keep its capabilities from the programs it starts itself.
func InitManager() error {
	client, err := ndmanager.FromEnv()
	manager = client
	if capsErr := ndmanager.KeepCapabilitiesPrivate(); capsErr != nil {
		err = errors.Join(err, fmt.Errorf("programs started by this process inherit its capabilities: %w", capsErr))
	}
	return err
}

// Managed reports whether nd-manager starts the named program for this process. The program then MUST be started
// through StartManagedProcess or RunManaged, which fail when nd-manager does: started directly, it has no privileges.
func Managed(program string) bool { return manager.Offers(program) }

// ManagedRunFailed reports whether err, from running the named program, only means that nd-manager did not run it to its
// end this time. That says nothing about the program or the system, and a later run can succeed.
func ManagedRunFailed(program string, err error) bool {
	if !Managed(program) {
		return false
	}
	return managedStartRefused(err) || slices.ContainsFunc([]error{
		ndmanager.ErrNoAnswer,
		ndmanager.ErrGone,
		ndmanager.ErrProtocol,
		ErrPreviousRunNotExited,
	}, func(target error) bool { return errors.Is(err, target) })
}

// SetManagerForTests replaces the channel to nd-manager. It returns a function that restores the previous one. It sets
// process-wide state, so tests using it MUST NOT run in parallel.
func SetManagerForTests(client *ndmanager.Client) func() {
	previous := manager
	manager = client
	return func() { manager = previous }
}

// managedProcess is the handle of a program that nd-manager runs. nd-manager signals and reaps it.
type managedProcess struct{ *ndmanager.Process }

// requestManaged asks nd-manager for a program and does not wait for the answer.
func requestManaged(ctx context.Context, opts ProcessOptions, program string, args []string) (managedProcess, error) {
	p, err := manager.Start(ctx, ndmanager.Request{
		Program:    program,
		Args:       args,
		Stdin:      opts.Stdin,
		Stdout:     opts.Stdout,
		Stderr:     opts.Stderr,
		ExtraFiles: opts.extraFiles,
	})
	return managedProcess{p}, unansweredBy(err)
}

// unansweredBy tells a start that nd-manager did not answer before the caller's deadline from a program that ran for too
// long.
func unansweredBy(err error) error {
	if errors.Is(err, context.DeadlineExceeded) {
		return fmt.Errorf("%w: %w", ndmanager.ErrNoAnswer, err)
	}
	return err
}

// startFailed reports that the program did not start in time and that nothing is left of it, as far as nd-manager can
// say. Call it only once the process is done.
func (p managedProcess) startFailed() bool {
	_, err := p.Wait()
	return p.Started(context.Background()) != nil && !errors.Is(err, ndmanager.ErrProtocol)
}

func (p managedProcess) observeExit() error { <-p.Done(); return nil }
func (p managedProcess) terminate() error   { p.Stop(); return nil }
func (p managedProcess) release() error     { return nil }
func (p managedProcess) reap() error {
	status, err := p.Wait()
	if err != nil {
		return err
	}
	if status != 0 {
		return managedExitError{status}
	}
	return nil
}

// startManagedProcess starts a program through nd-manager and returns once it runs.
func startManagedProcess(
	ctx context.Context,
	opts ProcessOptions,
	program string,
	args []string,
) (*Process, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	key := commandKey(program, args)
	if hasUnreaped(key) {
		return nil, ErrPreviousRunNotExited
	}
	opts, closeNull, err := opts.withNullDevice()
	if err != nil {
		return nil, err
	}
	defer closeNull()
	handle, err := requestManaged(ctx, opts, program, args)
	if err != nil {
		return nil, err
	}
	p := ownProcess(ctx, handle)
	if err := handle.Started(ctx); err != nil {
		// The end of ctx stops the program, and so does a missing answer, but it can take the time the policy gives it,
		// or not have started yet. A caller that starts it again must not get a second one beside it.
		giveUp(key, p.done)()
		return nil, unansweredBy(err)
	}
	return p, nil
}

func managedStartRefused(err error) bool {
	_, refused := errors.AsType[*ndmanager.RefusedError](err)
	return refused
}

// managedExitError is what exec.ExitError is for a child of this process. That one cannot be made from a wait status.
type managedExitError struct{ status syscall.WaitStatus }

func (e managedExitError) ExitCode() int { return e.status.ExitStatus() }

// Sys returns the syscall.WaitStatus, as os.ProcessState does.
func (e managedExitError) Sys() any { return e.status }

func (e managedExitError) Error() string {
	if e.status.Exited() {
		return fmt.Sprintf("exit status %d", e.status.ExitStatus())
	}
	text := "signal: " + e.status.Signal().String()
	if e.status.CoreDump() {
		text += " (core dumped)"
	}
	return text
}
