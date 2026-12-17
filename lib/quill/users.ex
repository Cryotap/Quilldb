defmodule Quill.Users do
  @moduledoc "Accounts: salted PBKDF2-HMAC-SHA256 hashes in an encrypted file."

  @iterations 600_000
  @roles %{"read" => :read, "write" => :write, "admin" => :admin}

  def put(dir, key, name, role, password) do
    cond do
      not Regex.match?(~r/\A[a-z0-9_]{1,32}\z/, name) -> {:error, "bad user name"}
      not Map.has_key?(@roles, role) -> {:error, "role must be read, write or admin"}
      byte_size(password) < 12 -> {:error, "password needs at least 12 characters"}
      true ->
        salt = :crypto.strong_rand_bytes(16)
        record = {@roles[role], salt, hash(password, salt)}
        save(dir, key, Map.put(load(dir, key), name, record))
    end
  end

  def delete(dir, key, name), do: save(dir, key, Map.delete(load(dir, key), name))

  def lookup(dir, key, name), do: Map.get(load(dir, key), name)

  @doc "Takes the same time whether or not the user exists."
  def verify(dir, key, name, password) do
    record = lookup(dir, key, name)
    {_, salt, expected} = record || {nil, <<0::128>>, <<0::256>>}
    match = :crypto.hash_equals(hash(password, salt), expected)
    if match and record != nil, do: {:ok, record}, else: :error
  end

  defp hash(password, salt),
    do: :crypto.pbkdf2_hmac(:sha256, password, salt, @iterations, 32)

  defp path(dir), do: Path.join(dir, "users")

  defp load(dir, key) do
    case File.read(path(dir)) do
      {:ok, sealed} ->
        {:ok, text} = Quill.Native.unseal(key, sealed)

        for line <- String.split(text, "\n", trim: true), into: %{} do
          [name, role, salt, hash] = String.split(line, ":")
          {name, {Map.fetch!(@roles, role), Base.decode64!(salt), Base.decode64!(hash)}}
        end

      {:error, :enoent} ->
        %{}
    end
  end

  defp save(dir, key, users) do
    File.mkdir_p!(dir)
    File.chmod!(dir, 0o700)

    text =
      for {name, {role, salt, hash}} <- users, into: "" do
        "#{name}:#{role}:#{Base.encode64(salt)}:#{Base.encode64(hash)}\n"
      end

    {:ok, sealed} = Quill.Native.seal(key, text)
    temp = path(dir) <> ".new"
    File.touch!(temp)
    File.chmod!(temp, 0o600)
    File.write!(temp, sealed, [:sync])
    File.rename!(temp, path(dir))
    :ok
  end
end
