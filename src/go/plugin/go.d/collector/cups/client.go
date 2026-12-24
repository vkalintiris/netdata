// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"

	"github.com/netdata/netdata/go/plugins/pkg/confopt"
	"github.com/netdata/netdata/go/plugins/pkg/web"
)

const (
	defaultPort = "631"

	// A queue or a job needs less than 300 bytes, and by default a server keeps 500 jobs.
	maxResponseSize = 8 * confopt.MiB

	ippContentType = "application/ipp"
)

// client sends IPP requests to one CUPS server.
type client struct {
	httpClient *http.Client
	requestURL string
	// address is for people. It has no password.
	address string
	// socketPath is empty for a server on the network.
	socketPath string
}

func newClient(ctx context.Context, rawURL string, cfg Config) (*client, error) {
	u, err := web.ParseURL(rawURL)
	if err != nil {
		return nil, err
	}

	clientCfg := web.ClientConfig{
		Timeout:           cfg.Timeout,
		TLSConfig:         cfg.TLSConfig,
		NotFollowRedirect: true,
		ResponseBodyLimit: maxResponseSize,
	}
	transport, err := web.NewHTTPTransport(ctx, clientCfg)
	if err != nil {
		return nil, fmt.Errorf("create HTTP transport: %w", err)
	}
	// libcups does not use a proxy either.
	transport.Proxy = nil

	c := &client{
		httpClient: web.NewHTTPClientWithTransport(clientCfg, transport),
		address:    u.Redacted(),
	}
	switch u.Scheme {
	case "unix":
		if u.Host != "" || u.Path == "" {
			return nil, errors.New("a 'unix' URL needs an absolute path, for example 'unix:///run/cups/cups.sock'")
		}
		c.socketPath = u.Path
		transport.DialContext = func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "unix", c.socketPath)
		}
		// cupsd refuses requests to a host name that it does not know.
		c.requestURL = "http://localhost/"
	case "http", "https":
		if u.Hostname() == "" {
			return nil, errors.New("the URL has no host")
		}
		if u.Port() == "" {
			u.Host = net.JoinHostPort(u.Hostname(), defaultPort)
		}
		u.Path = "/"
		c.requestURL = u.String()
	default:
		return nil, fmt.Errorf("unsupported URL scheme '%s': use 'unix://', 'http://' or 'https://'", u.Scheme)
	}
	return c, nil
}

// do sends the request and passes the content of the response to the visitor.
func (c *client) do(ctx context.Context, request ippRequest, visitor ippVisitor) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.requestURL, bytes.NewReader(request.encode()))
	if err != nil {
		return errors.New("cannot create the HTTP request")
	}
	req.Header.Set("Content-Type", ippContentType)
	req.Header.Set("User-Agent", "Netdata")

	resp, err := c.httpClient.Do(req)
	if err != nil {
		// The error of the client repeats the URL, which is not that of a Unix socket.
		if urlErr, ok := errors.AsType[*url.Error](err); ok {
			err = urlErr.Err
		}
		return err
	}
	defer web.CloseBody(resp)

	if resp.StatusCode == http.StatusUpgradeRequired {
		return errors.New("the server accepts only encrypted connections: use 'https://' in 'url'")
	}
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("the server answered with the HTTP status %d", resp.StatusCode)
	}
	if contentType := resp.Header.Get("Content-Type"); contentType != ippContentType {
		return errors.New("the server did not answer with IPP: it is not a CUPS server")
	}
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return fmt.Errorf("read the response: %w", err)
	}
	return decodeIPPResponse(body, visitor)
}

// close ends the connection. The next request opens a new one.
func (c *client) close() { c.httpClient.CloseIdleConnections() }
