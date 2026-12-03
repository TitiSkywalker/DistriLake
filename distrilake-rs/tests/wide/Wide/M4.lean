import Wide.Root
def m4 : Nat := root + 4
def fib4 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib4 n + fib4 (n + 1)
theorem t4 : fib4 22 = 17711 := by native_decide
