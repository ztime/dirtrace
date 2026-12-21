package sample

func Classify(x int, items []int) string {
	if x > 0 && x < 10 {
		return "small"
	}
	if x >= 10 {
		return "big"
	}
	for _, i := range items {
		for i > 0 {
			i--
		}
	}
	switch x {
	case -1:
		return "m"
	case -2:
		return "n"
	default:
		return "z"
	}
}

func a() int { return b() }
func b() int { return c() }
func c() int { return 1 }
func D() int { return a() }

type Store struct{}

func (s *Store) Save(x int) int  { return s.check(x) }
func (s *Store) check(x int) int { return x }
