// Command trio is a two-container demo for one Canaveral service replica.
//
//	/trio [web]    serves the page on :8080 and proxies tiles to the sidecar
//	/trio render   renders tiles on :8081
//
// Both containers share a network namespace and need no writable filesystem.
package main

import (
	"bytes"
	"context"
	"crypto/rand"
	_ "embed"
	"encoding/hex"
	"errors"
	"fmt"
	"image"
	"image/png"
	"io"
	"log"
	"math"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"strconv"
	"syscall"
	"time"
)

//go:embed index.html
var index []byte

const (
	webAddress    = ":8080"
	renderAddress = ":8081"
	sidecarURL    = "http://127.0.0.1:8081"

	columns  = 8
	rows     = 4
	tileSize = 128
	maxSeed  = 9999

	renderSlots  = 2
	renderWait   = 6 * time.Second
	proxyTimeout = 8 * time.Second
	probeTimeout = 2 * time.Second
	maxTileBytes = 512 << 10
)

func main() {
	mode, err := parseMode(os.Args[1:])
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(2)
	}
	if err := run(mode); err != nil {
		log.Fatal(err)
	}
}

func parseMode(args []string) (string, error) {
	if len(args) == 0 {
		return "web", nil
	}
	if len(args) == 1 && (args[0] == "web" || args[0] == "render") {
		return args[0], nil
	}
	return "", errors.New("usage: trio [web|render]")
}

func run(mode string) error {
	var server *http.Server
	address := webAddress
	if mode == "render" {
		id, err := processID()
		if err != nil {
			return err
		}
		address = renderAddress
		server = newServer(newRenderHandler(id), true)
	} else {
		// A new connection per request lets the TCP route pick a replica
		// for every tile.
		server = newServer(newWebHandler(sidecarURL, newSidecarClient()), false)
	}
	listener, err := net.Listen("tcp4", address)
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	failed := make(chan error, 1)
	go func() { failed <- server.Serve(listener) }()
	log.Printf("trio %s listening on %s", mode, address)
	select {
	case err := <-failed:
		return err
	case <-ctx.Done():
		deadline, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		return server.Shutdown(deadline)
	}
}

func newServer(handler http.Handler, keepAlive bool) *http.Server {
	server := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 3 * time.Second,
		ReadTimeout:       5 * time.Second,
		WriteTimeout:      12 * time.Second,
		IdleTimeout:       30 * time.Second,
		MaxHeaderBytes:    8 << 10,
	}
	server.SetKeepAlivesEnabled(keepAlive)
	return server
}

func processID() (string, error) {
	var raw [4]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

type tileRequest struct{ x, y, seed int }

// parseTile accepts exactly one plain decimal value for each of x, y and seed.
// Other parameters are ignored.
func parseTile(rawQuery string) (tileRequest, error) {
	var tile tileRequest
	query, err := url.ParseQuery(rawQuery)
	if err != nil {
		return tile, errors.New("malformed query")
	}
	for _, field := range []struct {
		name   string
		max    int
		target *int
	}{{"x", columns - 1, &tile.x}, {"y", rows - 1, &tile.y}, {"seed", maxSeed, &tile.seed}} {
		values := query[field.name]
		valid := len(values) == 1 && len(values[0]) >= 1 && len(values[0]) <= 4
		value := 0
		if valid {
			for _, digit := range []byte(values[0]) {
				if digit < '0' || digit > '9' {
					valid = false
					break
				}
				value = value*10 + int(digit-'0')
			}
		}
		if !valid || value > field.max {
			return tile, fmt.Errorf("%s must be an integer from 0 to %d", field.name, field.max)
		}
		*field.target = value
	}
	return tile, nil
}

func getOnly(next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			w.Header().Set("Allow", http.MethodGet)
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		next(w, r)
	}
}

// Sidecar.

func newRenderHandler(id string) http.Handler {
	slots := make(chan struct{}, renderSlots)
	mux := http.NewServeMux()
	mux.HandleFunc("/health", getOnly(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("X-Sidecar", id)
		w.Header().Set("Cache-Control", "no-store")
		io.WriteString(w, "ok\n")
	}))
	mux.HandleFunc("/tile", getOnly(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Sidecar", id)
		tile, err := parseTile(r.URL.RawQuery)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		wait, cancel := context.WithTimeout(r.Context(), renderWait)
		defer cancel()
		select {
		case slots <- struct{}{}:
		case <-wait.Done():
			http.Error(w, "renderer busy", http.StatusServiceUnavailable)
			return
		}
		var body bytes.Buffer
		encoder := png.Encoder{CompressionLevel: png.BestSpeed}
		err = encoder.Encode(&body, renderTile(tile))
		<-slots
		if err != nil {
			http.Error(w, "render failed", http.StatusInternalServerError)
			return
		}
		writePNG(w, body.Bytes())
	}))
	return mux
}

func writePNG(w http.ResponseWriter, body []byte) {
	w.Header().Set("Content-Type", "image/png")
	w.Header().Set("Content-Length", strconv.Itoa(len(body)))
	w.Header().Set("Cache-Control", "no-store")
	w.Write(body)
}

// Web.

func newSidecarClient() *http.Client {
	return &http.Client{
		Timeout: proxyTimeout,
		Transport: &http.Transport{
			// The companion is on loopback, so never consult a proxy.
			Proxy:               nil,
			DialContext:         (&net.Dialer{Timeout: time.Second}).DialContext,
			MaxIdleConnsPerHost: 4,
			IdleConnTimeout:     15 * time.Second,
		},
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
}

type sidecarReply struct {
	status int
	id     string
	kind   string
	body   []byte
}

func askSidecar(ctx context.Context, client *http.Client, target string) (sidecarReply, error) {
	var reply sidecarReply
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return reply, err
	}
	response, err := client.Do(request)
	if err != nil {
		return reply, err
	}
	defer response.Body.Close()
	reply.status = response.StatusCode
	reply.kind = response.Header.Get("Content-Type")
	reply.id = response.Header.Get("X-Sidecar")
	if raw, err := hex.DecodeString(reply.id); err != nil || len(raw) != 4 {
		return reply, errors.New("sidecar sent no valid id")
	}
	reply.body, err = io.ReadAll(io.LimitReader(response.Body, maxTileBytes+1))
	if err == nil && len(reply.body) > maxTileBytes {
		err = errors.New("sidecar response too large")
	}
	return reply, err
}

// setWorker reports the address that this replica accepted the request on.
func setWorker(w http.ResponseWriter, r *http.Request) {
	if local, ok := r.Context().Value(http.LocalAddrContextKey).(*net.TCPAddr); ok {
		if ip := local.IP.To4(); ip != nil {
			w.Header().Set("X-Worker", ip.String())
		}
	}
}

func newWebHandler(sidecar string, client *http.Client) http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/", getOnly(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/" {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Content-Length", strconv.Itoa(len(index)))
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Write(index)
	}))
	mux.HandleFunc("/health", getOnly(func(w http.ResponseWriter, r *http.Request) {
		setWorker(w, r)
		w.Header().Set("Cache-Control", "no-store")
		ctx, cancel := context.WithTimeout(r.Context(), probeTimeout)
		defer cancel()
		reply, err := askSidecar(ctx, client, sidecar+"/health")
		if err != nil || reply.status != http.StatusOK {
			http.Error(w, "sidecar unavailable", http.StatusBadGateway)
			return
		}
		w.Header().Set("X-Sidecar", reply.id)
		io.WriteString(w, "ok\n")
	}))
	mux.HandleFunc("/tile", getOnly(func(w http.ResponseWriter, r *http.Request) {
		setWorker(w, r)
		tile, err := parseTile(r.URL.RawQuery)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		// Forward only the validated values.
		target := fmt.Sprintf("%s/tile?x=%d&y=%d&seed=%d", sidecar, tile.x, tile.y, tile.seed)
		reply, err := askSidecar(r.Context(), client, target)
		if err == nil && reply.status == http.StatusServiceUnavailable {
			w.Header().Set("X-Sidecar", reply.id)
			http.Error(w, "renderer busy", http.StatusServiceUnavailable)
			return
		}
		if err != nil || reply.status != http.StatusOK || reply.kind != "image/png" {
			http.Error(w, "sidecar unavailable", http.StatusBadGateway)
			return
		}
		w.Header().Set("X-Sidecar", reply.id)
		writePNG(w, reply.body)
	}))
	return mux
}

// Art: swirled, domain-warped gradient noise, lit as a relief and traced with
// bright filaments. All tiles of a seed are windows onto one 1024x512 image.

const (
	imageHeight = rows * tileSize
	samples     = 2 // per pixel and axis
	grid        = tileSize*samples + 1
)

var palettes = [...][6]uint32{
	{0x0b1035, 0x1557c0, 0x12d6c5, 0xfff08a, 0xff5a36, 0xa3167f},
	{0x14063a, 0x6a11cb, 0xf72585, 0xff9e00, 0xffe66d, 0x00bbf9},
	{0x1b0a5c, 0x0077ff, 0x00f5a0, 0xffe000, 0xff2e63, 0x7b2ff7},
	{0x03045e, 0x0096c7, 0xcaf0f8, 0xffb703, 0xe5383b, 0x3c096c},
	{0x100b2e, 0x3a36e0, 0x4cc9f0, 0x80ffdb, 0xf9c74f, 0xf94144},
}

type vortex struct{ x, y, radius, turn float64 }

type scene struct {
	permutation                      [256]uint8
	gradients                        [16][2]float64
	palette                          [6]uint32
	originX, originY                 float64
	scale, warp, filaments, hueShift float64
	vortices                         [3]vortex
}

// splitmix64 keeps a seed's picture independent of the Go release.
func splitmix64(state *uint64) float64 {
	*state += 0x9e3779b97f4a7c15
	z := *state
	z = (z ^ z>>30) * 0xbf58476d1ce4e5b9
	z = (z ^ z>>27) * 0x94d049bb133111eb
	z ^= z >> 31
	return float64(z>>11) / (1 << 53)
}

func newScene(seed int) *scene {
	state := uint64(seed) ^ 0x7452696f41727421
	random := func() float64 { return splitmix64(&state) }
	s := &scene{palette: palettes[seed%len(palettes)]}
	for i := range s.permutation {
		s.permutation[i] = uint8(i)
	}
	for i := len(s.permutation) - 1; i > 0; i-- {
		j := int(random() * float64(i+1))
		s.permutation[i], s.permutation[j] = s.permutation[j], s.permutation[i]
	}
	for i := range s.gradients {
		angle := (float64(i) + 0.5) * math.Pi / 8
		s.gradients[i] = [2]float64{math.Cos(angle) * 1.41, math.Sin(angle) * 1.41}
	}
	s.originX, s.originY = random()*64, random()*64
	s.scale = 2.1 + random()*0.9
	s.warp = 1.6 + random()*0.9
	s.filaments = 5 + random()*4
	s.hueShift = random()
	for i := range s.vortices {
		v := &s.vortices[i]
		v.x = (float64(i) + 0.2 + 0.6*random()) * 2 / 3
		v.y = 0.15 + 0.7*random()
		v.radius = 0.18 + 0.22*random()
		sign := 1.0
		if random() < 0.5 {
			sign = -1
		}
		v.turn = sign * (2 + 2.5*random())
	}
	return s
}

func (s *scene) gradient(ix, iy int, dx, dy float64) float64 {
	hash := s.permutation[(int(s.permutation[ix&255])+iy)&255]
	g := &s.gradients[hash&15]
	return g[0]*dx + g[1]*dy
}

func fade(t float64) float64 { return t * t * t * (t*(t*6-15) + 10) }

func (s *scene) noise(x, y float64) float64 {
	floorX, floorY := math.Floor(x), math.Floor(y)
	ix, iy := int(floorX), int(floorY)
	fx, fy := x-floorX, y-floorY
	u, v := fade(fx), fade(fy)
	a := s.gradient(ix, iy, fx, fy)
	b := s.gradient(ix+1, iy, fx-1, fy)
	c := s.gradient(ix, iy+1, fx, fy-1)
	d := s.gradient(ix+1, iy+1, fx-1, fy-1)
	top := a + (b-a)*u
	return top + (c+(d-c)*u-top)*v
}

func (s *scene) fbm(x, y float64, octaves int) float64 {
	sum, amplitude := 0.0, 0.5
	for i := 0; i < octaves; i++ {
		sum += amplitude * s.noise(x, y)
		x, y = 1.6*x-1.2*y+1.7, 1.2*x+1.6*y+9.2
		amplitude *= 0.48
	}
	return sum
}

type point struct{ height, flow, rx, ry float64 }

// field takes coordinates in image heights: u spans 0..2 and v spans 0..1.
func (s *scene) field(u, v float64) point {
	for _, w := range s.vortices {
		dx, dy := u-w.x, v-w.y
		sin, cos := math.Sincos(w.turn * math.Exp(-(dx*dx+dy*dy)/(w.radius*w.radius)))
		u, v = w.x+cos*dx-sin*dy, w.y+sin*dx+cos*dy
	}
	x, y := u*s.scale+s.originX, v*s.scale+s.originY
	qx, qy := s.fbm(x, y, 4), s.fbm(x+5.2, y+1.3, 4)
	rx := s.fbm(x+s.warp*qx+1.7, y+s.warp*qy+9.2, 4)
	ry := s.fbm(x+s.warp*qx+8.3, y+s.warp*qy+2.8, 4)
	return point{
		height: s.fbm(x+s.warp*rx, y+s.warp*ry, 5),
		flow:   math.Hypot(qx, qy),
		rx:     rx,
		ry:     ry,
	}
}

func clamp(x, low, high float64) float64 {
	if x < low {
		return low
	}
	if x > high {
		return high
	}
	return x
}

// ramp reads the cyclic palette at t, where one unit is a full cycle.
func (s *scene) ramp(t float64) (color [3]float64) {
	position := (t - math.Floor(t)) * float64(len(s.palette))
	whole := math.Floor(position)
	i := int(whole) % len(s.palette)
	from, to := s.palette[i], s.palette[(i+1)%len(s.palette)]
	k := position - whole
	k = k * k * (3 - 2*k)
	for channel := range color {
		shift := 16 - 8*channel
		a, b := float64(from>>shift&255), float64(to>>shift&255)
		color[channel] = a + (b-a)*k
	}
	return color
}

// shade colors sample p, using its right and lower neighbors for the relief.
func (s *scene) shade(p point, right, below float64) (color [3]float64) {
	t := s.hueShift + 0.95*p.height + 0.55*p.flow + 0.45*p.ry
	base, hot := s.ramp(t), s.ramp(t+0.38)
	gx := (right - p.height) * imageHeight * samples
	gy := (below - p.height) * imageHeight * samples
	light := clamp((0.55*gx+0.62*gy+6*0.56)/math.Sqrt(gx*gx+gy*gy+36), 0, 1)
	specular := math.Pow(light, 12) * 70
	phase := p.height*s.filaments + p.rx*1.5
	line := math.Pow(math.Abs(phase-math.Floor(phase)-0.5)*2, 10)
	glow := clamp((p.rx-0.05)*2.2, 0, 1)
	for channel := range color {
		value := base[channel]*(0.5+0.75*light) + specular
		value += (hot[channel]*1.1 + 45 - value) * line * 0.6
		value += (hot[channel] - value) * glow * 0.35
		color[channel] = clamp(value, 0, 255)
	}
	return color
}

func renderTile(tile tileRequest) *image.RGBA {
	s := newScene(tile.seed)
	points := make([]point, grid*grid)
	for j := 0; j < grid; j++ {
		v := (float64(tile.y*tileSize) + (float64(j)+0.5)/samples) / imageHeight
		for i := 0; i < grid; i++ {
			u := (float64(tile.x*tileSize) + (float64(i)+0.5)/samples) / imageHeight
			points[j*grid+i] = s.field(u, v)
		}
	}
	out := image.NewRGBA(image.Rect(0, 0, tileSize, tileSize))
	for y := 0; y < tileSize; y++ {
		for x := 0; x < tileSize; x++ {
			var sum [3]float64
			for b := 0; b < samples; b++ {
				for a := 0; a < samples; a++ {
					k := (y*samples+b)*grid + x*samples + a
					color := s.shade(points[k], points[k+1].height, points[k+grid].height)
					for channel := range sum {
						sum[channel] += color[channel]
					}
				}
			}
			offset := out.PixOffset(x, y)
			for channel := range sum {
				out.Pix[offset+channel] = uint8(sum[channel]/(samples*samples) + 0.5)
			}
			out.Pix[offset+3] = 255
		}
	}
	return out
}
