/* A program that drives the whole surface, built once as C and once as C++.
 *
 * Rust tests exercise these functions as Rust. This one proves the generated header compiles and
 * links in both languages, and that a caller reaches every part of the engine. */

#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "obby_ffi.h"

/* One call hands over one buffer, so everything queued so far is read in a loop. */
static void expect_sent(obby_client_t *client, const char *needle) {
    char sent[8192] = {0};
    size_t used = 0;
    for (obby_bytes_t out = obby_client_poll_transmit(client); out.len > 0;
         out = obby_client_poll_transmit(client)) {
        assert(used + out.len < sizeof sent);
        memcpy(sent + used, out.ptr, out.len);
        used += out.len;
        obby_client_free_bytes(out);
    }
    assert(strstr(sent, needle) != NULL);
}

/* Every event that waits, as one JSON list that has to hold all of the needles. */
static void expect_events(obby_client_t *client, const char *first, const char *second) {
    char *events = obby_client_poll_events_json(client);
    assert(events != NULL);
    assert(strstr(events, first) != NULL);
    assert(second == NULL || strstr(events, second) != NULL);
    obby_client_free_string(events);
}

int main(void) {
    assert(obby_client_new("not a config") == NULL);
    obby_client_t *client = obby_client_new("{\"nick\":\"ctest\",\"retention\":50}");
    assert(client != NULL);

    const uint8_t seed[32] = {7};
    assert(obby_client_seed_random(client, seed, sizeof seed));
    assert(!obby_client_seed_random(client, seed, 31));
    obby_client_handle_connected(client, true, 0, 0);
    expect_sent(client, "CAP LS 302");

    const char *welcome = ":server CAP * LS :message-tags draft/chathistory draft/read-marker\r\n"
                          ":server CAP * ACK :message-tags draft/chathistory draft/read-marker\r\n"
                          ":server 001 ctest :Welcome\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)welcome, strlen(welcome), 0, 0);

    expect_events(client, "{\"type\":\"registered\"", "\"nick\":\"ctest\"");
    expect_events(client, "[]", NULL);

    assert(obby_client_send(client, "{\"type\":\"join\",\"channel\":\"#obby\"}", 0, 0));
    expect_sent(client, "JOIN #obby");

    assert(obby_client_send(client,
        "{\"type\":\"send\",\"id\":6,\"target\":\"#obby\",\"text\":\"hello from C\"}", 0, 0));
    expect_sent(client, "PRIVMSG #obby :hello from C");

    assert(obby_client_send(client,
        "{\"type\":\"send\",\"id\":7,\"target\":\"#obby\",\"text\":\"agreed\","
        "\"reply_to\":\"msg123\"}", 0, 0));
    expect_sent(client, "@+draft/reply=msg123 PRIVMSG #obby agreed");
    assert(!obby_client_send(client, "{\"type\":\"part\"}", 0, 0));
    char *why = obby_client_last_error();
    assert(strcmp(why, "the field `channel` is missing") == 0);
    obby_client_free_string(why);

    assert(obby_client_send(client,
        "{\"type\":\"set_typing\",\"target\":\"#obby\",\"state\":\"active\"}", 0, 0));
    expect_sent(client, "+typing=active");

    assert(obby_client_send(client,
        "{\"type\":\"add_reaction\",\"target\":\"#obby\",\"msgid\":\"msg123\","
        "\"emoji\":\"\xf0\x9f\x91\x8d\"}", 0, 0));
    expect_sent(client, "TAGMSG #obby");

    assert(obby_client_send(client,
        "{\"type\":\"history\",\"id\":9,\"target\":\"#obby\",\"limit\":50,"
        "\"range\":{\"type\":\"before\",\"at\":{\"msgid\":\"m1\",\"time_ms\":1}}}", 5000, 5000));
    expect_sent(client, "CHATHISTORY BEFORE #obby timestamp=1970-01-01T00:00:00.012Z 50");

    const char *logged_in = ":server 900 ctest ctest!u@h ctest :Logged in\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)logged_in, strlen(logged_in), 0, 0);
    assert(obby_client_send(client,
        "{\"type\":\"mark_read\",\"target\":\"#obby\",\"at_ms\":1788688800123}", 0, 0));
    expect_sent(client, "MARKREAD #obby timestamp=2026-09-06T10:00:00.123Z");

    const char *in_channel = ":server CAP ctest ACK :obsidianirc/voice\r\n"
                             ":ctest!u@h JOIN ^general\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)in_channel, strlen(in_channel), 0, 0);
    assert(obby_client_send(client,
        "{\"type\":\"send_voice_signal\",\"channel\":\"^general\","
        "\"signal\":{\"type\":\"join\"}}", 0, 0));
    expect_sent(client, "TAGMSG ^general");

    const char *in_call =
        "@obsidianirc/rtc={\"type\":\"joined\"} :server TAGMSG ctest\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)in_call, strlen(in_call), 0, 0);
    char *state = obby_client_state_json(client);
    assert(state != NULL && strstr(state, "\"channel\":\"^general\"") != NULL);
    obby_client_free_string(state);
    assert(obby_client_send(client,
        "{\"type\":\"request_call_offer\",\"channel\":\"^general\"}", 0, 0));

    const char *kicked = ":op!u@h KICK ^general ctest :bye\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)kicked, strlen(kicked), 0, 0);
    expect_events(client, "{\"type\":\"call_offer_needed\"", "{\"type\":\"call_ended\"");

    /* so much at once uses up what the server lets us send ahead, so a minute goes by */
    const char *offer = ":server CAP * LS :draft/account-registration\r\n"
                        ":server CAP * ACK :draft/account-registration\r\n"
                        ":server REGISTER VERIFICATION_REQUIRED alice :Check your mail\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)offer, strlen(offer), 60000, 0);
    expect_events(client, "\"verification_required\"", "\"account\":\"alice\"");

    assert(obby_client_send(
        client, "{\"type\":\"verify\",\"account\":\"alice\",\"code\":\"123456\"}", 60000, 0));
    expect_sent(client, "VERIFY alice 123456");
    assert(!obby_client_send(client, "{\"type\":\"verify\"}", 60000, 0));
    assert(obby_client_send(
        client, "{\"type\":\"manage_two_factor\",\"request\":{\"type\":\"list\"}}", 60000, 0));
    expect_events(client, "{\"type\":\"command_refused\"", "\"draft/account-2fa\"");

    assert(obby_client_send(client,
        "{\"type\":\"watch_nicks\",\"nicks\":[\"alice\",\"bob\"]}", 60000, 0));
    expect_sent(client, "MONITOR + alice,bob");

    obby_client_check_link(client, 61000, 1788688800123);
    expect_sent(client, "PING ctest");
    assert(obby_client_update_config(client, "{\"nick\":\"other\"}"));
    assert(!obby_client_update_config(client, "not a config"));
    assert(obby_client_send(client, "{\"type\":\"quit\",\"reason\":\"bye\"}", 61000, 0));
    expect_sent(client, "QUIT bye");
    obby_client_reconnect_now(client);

    obby_client_handle_disconnected(client);
    assert(obby_client_safety_number(client) == NULL);
    assert(!obby_client_load_keys(client, "{}"));
    assert(obby_client_load_keys(client, "{\"version\":1,\"peers\":[]}"));
    assert(obby_client_send(
        client, "{\"type\":\"encryption\",\"nick\":\"bob\",\"action\":{\"type\":\"start\"}}", 0, 0));
    assert(obby_client_send(
        client, "{\"type\":\"send_raw_line\",\"line\":\"PRIVMSG bob :a secret\"}", 0, 0));
    /* nobody can agree on keys without a connection, so nothing may go out */
    assert(obby_client_poll_transmit(client).len == 0);
    expect_events(client, "{\"type\":\"command_refused\"", "\"reason\":{\"type\":\"disconnected\"}");
    assert(obby_client_send(client, "{\"type\":\"reset_encryption_identity\"}", 0, 0));
    char *number = obby_client_safety_number(client);
    assert(number != NULL);
    obby_client_free_string(number);

    const char *photo = "a photo";
    obby_bytes_t upload = {NULL, 0};
    char *opener = NULL;
    assert(obby_client_encrypt_file(client, (const uint8_t *)photo, strlen(photo), &upload,
                                    &opener));
    char key[64] = {0};
    char nonce[64] = {0};
    assert(sscanf(opener, "{\"key\":\"%63[^\"]\",\"nonce\":\"%63[^\"]\"}", key, nonce) == 2);
    obby_bytes_t opened = {NULL, 0};
    assert(obby_client_decrypt_file(upload.ptr, upload.len, key, nonce, &opened));
    assert(opened.len == strlen(photo) && memcmp(opened.ptr, photo, opened.len) == 0);
    obby_client_free_bytes(opened);
    assert(!obby_client_decrypt_file(upload.ptr, upload.len - 1, key, nonce, &opened));
    obby_client_free_bytes(upload);
    obby_client_free_string(opener);

    const char *untimed = ":bob!u@h PRIVMSG other :hi\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)untimed, strlen(untimed), 62000,
                             1788688900456);
    char *messages = obby_client_messages_json(client, "bob", NULL, 1);
    assert(messages != NULL && strstr(messages, "\"time_ms\":1788688900456") != NULL);
    obby_client_free_string(messages);

    uint64_t timeout = 0;
    obby_client_poll_timeout(client, &timeout);

    obby_client_free(client);
    printf("obby-client %s: the C surface works\n", obby_client_version());
    return 0;
}
