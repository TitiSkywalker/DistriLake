import Wide.Root
def m10 : Nat := root + 10
def fib10 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib10 n + fib10 (n + 1)
theorem t10 : fib10 22 = 17711 := by native_decide
