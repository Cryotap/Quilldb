defmodule Quill do
  @moduledoc """
  Embedded use, without the network:

      {:ok, db} = Quill.open("app.quill", passphrase)
      Quill.run(db, "find users when age > ?", [18])
  """

  @doc "Unlocks the encryption key for the database file `path`, creating it on first use."
  def unlock(path, passphrase), do: Quill.Native.unlock(path, passphrase)

  def open(path, passphrase) do
    with {:ok, key} <- unlock(path, passphrase), do: Quill.Native.open(key)
  end

  @doc """
  Runs `[{command, params}]` as one transaction: all changes are saved, or none.
  Returns `{:ok, results}` or `{:error, message}`.
  """
  def batch(db, commands, role \\ :admin),
    do: Quill.Native.batch(db, commands, role, false)

  @doc """
  Changes the passphrase of the database at `path` (and its users file).
  The database must be closed. Take a backup first.
  """
  def rekey(path, old, new) do
    with {:ok, :ok} <- Quill.Native.rekey(path, old, new), do: :ok
  end

  @doc """
  Changes the passphrase instantly without rewriting data. The database must
  be closed. A recovery key keeps working.
  """
  def change_passphrase(path, old, new) do
    with {:ok, :ok} <- Quill.Native.change_passphrase(path, old, new), do: :ok
  end

  @doc """
  Adds a random recovery key that opens the database like a passphrase.
  Print it and keep it somewhere safe. The database must be closed.
  """
  def add_recovery_key(path, passphrase), do: Quill.Native.add_recovery_key(path, passphrase)

  @doc "Removes the passphrase or recovery key `secret`; `passphrase` must be a different working one."
  def revoke_key(path, passphrase, secret) do
    with {:ok, :ok} <- Quill.Native.revoke_key(path, passphrase, secret), do: :ok
  end

  @doc """
  Returns a short text that proves how far the database had got. Keep copies
  somewhere an attacker cannot reach. See the usage guide, "Detecting rollback".
  """
  def anchor(db), do: Quill.Native.anchor(db)

  @doc "Copies the database to a new encrypted file while it stays open."
  def backup(db, to) do
    with {:ok, :ok} <- Quill.Native.backup(db, to), do: :ok
  end

  @doc false
  def passphrase! do
    key = System.get_env("QUILL_KEY") || raise "set QUILL_KEY to the encryption passphrase"
    # Do not pass it on to programs started later.
    System.delete_env("QUILL_KEY")
    key
  end

  @doc """
  Runs one command. Values must be passed in `params`, one per `?`.
  """
  def run(db, command, params \\ [], role \\ :admin),
    do: Quill.Native.run(db, command, params, role, false)
end
