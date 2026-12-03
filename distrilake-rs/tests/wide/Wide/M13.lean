import Wide.Root
def m13 : Nat := root + 13
def fib13 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib13 n + fib13 (n + 1)
theorem t13 : fib13 22 = 17711 := by native_decide
