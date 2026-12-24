// SPDX-License-Identifier: GPL-3.0-or-later

package runtimehost

import (
	"context"
	"errors"
	"math/rand/v2"
	"time"

	"github.com/netdata/netdata/go/plugins/plugin/dem/synthetic/browserruntime"
)

const (
	// nd-manager returns from an Agent release that fails in its first minutes. A
	// download for such a release would be for nothing.
	updateSettle   = 10 * time.Minute
	updateRetry    = 15 * time.Minute
	updateRetryMax = 24 * time.Hour
)

type releaseLoader = func(context.Context) (browserruntime.VerifiedRelease, error)

// updateDelay is the time before the next attempt. Jobs that wait for a runtime
// get the first one at once.
func updateDelay(failures int, ready bool) time.Duration {
	switch {
	case failures > 0:
		// The shift stops where the delay is above its limit anyway.
		delay := min(updateRetry<<min(failures-1, 10), updateRetryMax)
		return delay + rand.N(delay/4)
	case ready:
		return updateSettle + rand.N(updateSettle)
	default:
		return 0
	}
}

// FollowAgent lets Run replace an installed runtime of another Agent release with
// the one of this Agent, if its administrator permitted automatic updates. nd-manager
// updates only the Agent, so nothing else would do this. Call it before Run. Builds
// without a release identity have no runtime of their own to follow.
func (h *Host) FollowAgent(load releaseLoader) {
	if h.store == nil || AgentRelease().Validate() != nil || errors.Is(h.setupErr, browserruntime.ErrUnavailable) {
		return
	}
	h.load = load
}

// followAgent ends with the first success: the Agent release is that of the process.
func (h *Host) followAgent(ctx context.Context) {
	for failures := 0; ; failures++ {
		select {
		case <-ctx.Done():
			return
		case <-time.After(h.updateDelay(failures, h.Ready() == nil)):
		}
		err := h.update(ctx)
		if ctx.Err() != nil {
			return
		}
		h.setMaintenance("update", err)
		if err == nil {
			return
		}
	}
}

func (h *Host) update(ctx context.Context) error {
	candidate, err := h.store.BeginPublishedInstall(
		ctx,
		browserruntime.ReleaseInstallOptions{Operation: browserruntime.FollowRelease},
		h.load,
	)
	if errors.Is(err, browserruntime.ErrManualUpdates) {
		return nil
	}
	if err != nil {
		return err
	}
	if candidate != nil {
		h.log.Infof("preparing the browser runtime of Agent release %s", candidate.Manifest().Version)
		err := candidate.Download(ctx)
		if err == nil {
			err = candidate.Select()
		}
		if err := errors.Join(err, candidate.Close()); err != nil {
			return err
		}
	}
	return h.adoptSelected()
}

// adoptSelected gives the next executions the selected runtime. Executions in
// progress keep theirs through their own protection.
func (h *Host) adoptSelected() error {
	consumer, err := h.store.AcquireSelected()
	if err != nil {
		return err
	}
	identity := consumer.Manifest().Identity()
	h.use.Lock()
	h.mu.Lock()
	if h.identity != nil && *h.identity == identity {
		h.mu.Unlock()
		h.use.Unlock()
		return consumer.Close()
	}
	previous := h.consumer
	h.consumer, h.identity, h.setupErr = consumer, &identity, nil
	waiting := h.subscription
	h.mu.Unlock()
	h.use.Unlock()
	h.log.Noticef("browser jobs now use the runtime of Agent release %s", identity.Version)
	if waiting != nil {
		waiting.notify(DependencyKind, DependencyName)
	}
	if previous != nil {
		return previous.Close()
	}
	return nil
}

type subscription struct {
	notify func(kind, name string)
}

// SubscribeDependencies wakes the jobs of one Agent run that wait for a runtime.
func (h *Host) SubscribeDependencies(notify func(kind, name string)) func() {
	sub := &subscription{notify: notify}
	h.mu.Lock()
	h.subscription = sub
	h.mu.Unlock()
	return func() {
		h.mu.Lock()
		if h.subscription == sub {
			h.subscription = nil
		}
		h.mu.Unlock()
	}
}
