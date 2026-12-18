defmodule Quill.Native do
  @moduledoc false
  use Rustler, otp_app: :quill, crate: "quill_nif"

  def unlock(_path, _passphrase), do: :erlang.nif_error(:nif_not_loaded)
  def seal(_key, _plain), do: :erlang.nif_error(:nif_not_loaded)
  def unseal(_key, _sealed), do: :erlang.nif_error(:nif_not_loaded)
  def batch(_db, _commands, _role, _typed), do: :erlang.nif_error(:nif_not_loaded)
  def backup(_db, _to), do: :erlang.nif_error(:nif_not_loaded)
  def anchor(_db), do: :erlang.nif_error(:nif_not_loaded)
  def rekey(_path, _old, _new), do: :erlang.nif_error(:nif_not_loaded)
  def change_passphrase(_path, _old, _new), do: :erlang.nif_error(:nif_not_loaded)
  def add_recovery_key(_path, _passphrase), do: :erlang.nif_error(:nif_not_loaded)
  def revoke_key(_path, _passphrase, _secret), do: :erlang.nif_error(:nif_not_loaded)
  def open(_key), do: :erlang.nif_error(:nif_not_loaded)
  def run(_db, _command, _params, _role, _typed), do: :erlang.nif_error(:nif_not_loaded)
end
