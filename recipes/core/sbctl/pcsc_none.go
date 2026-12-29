// Added to github.com/go-piv/piv-go/v2/piv, which has no smart card support
// without cgo and libpcsclite. sbctl then reports that no YubiKey is present.

//go:build linux && !cgo

package piv

import "errors"

var errNoSmartCards = errors.New("built without smart card support")

type scContext struct{}

func newSCContext() (*scContext, error)                { return nil, errNoSmartCards }
func (c *scContext) Close() error                      { return errNoSmartCards }
func (c *scContext) ListReaders() ([]string, error)    { return nil, errNoSmartCards }
func (c *scContext) Connect(string) (*scHandle, error) { return nil, errNoSmartCards }

type scHandle struct{}

func (h *scHandle) Close() error          { return errNoSmartCards }
func (h *scHandle) Begin() (*scTx, error) { return nil, errNoSmartCards }

type scTx struct{}

func (t *scTx) Close() error                          { return errNoSmartCards }
func (t *scTx) transmit([]byte) (bool, []byte, error) { return false, nil, errNoSmartCards }
